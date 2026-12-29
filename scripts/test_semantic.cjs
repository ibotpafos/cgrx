const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { transact } = require('./semantic-transaction.cjs');
const { createHash } = require('node:crypto');
const { spawnSync } = require('node:child_process');
const test = require('node:test');

test('preserves a concurrent save between final validation and publication', () => {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'cgrx-save-')));
  const file = path.join(root,'x.ts');
  const read = fs.readFileSync;
  const hash = value => createHash('sha256').update(value).digest('hex');
  try {
    fs.writeFileSync(file,'before');
    let seen=0;
    fs.readFileSync=function(name,...args) {
      const data=read(name,...args);
      if (name===file && ++seen===2) fs.writeFileSync(file,'editor');
      return data;
    };
    const edit = {file:'x.ts',before:'before',after:'after',sha256:hash('before'),resultSha256:hash('after')};
    assert.throws(()=>transact(root,[edit]),/Source changed/);
    assert.equal(read(file,'utf8'),'editor');
  } finally { fs.readFileSync=read; fs.rmSync(root,{recursive:true,force:true}); }
});

test('interruption after publication permits rollback without manual unlock', () => {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'cgrx-kill-')));
  const hash = value => createHash('sha256').update(value).digest('hex');
  const file = path.join(root,'x.ts');
  try {
    fs.writeFileSync(file,'before');
    const edit = {file:'x.ts',before:'before',after:'after',sha256:hash('before'),resultSha256:hash('after')};
    const script = `
      const fs=require('node:fs');
      const {transact}=require(process.argv[1]);
      fs.rmSync=()=>process.kill(process.pid,'SIGKILL');
      transact(process.cwd(), [JSON.parse(process.argv[2])]);`;
    const child = spawnSync(process.execPath,['-e',script,require.resolve('./semantic-transaction.cjs'),JSON.stringify(edit)],{cwd:root});
    assert.equal(child.signal,'SIGKILL');
    assert.equal(fs.readFileSync(file,'utf8'),'after');
    transact(root,null,fs.readdirSync(root).find(f=>f.endsWith('.json')));
    assert.equal(fs.readFileSync(file,'utf8'),'before');
  } finally { fs.rmSync(root,{recursive:true,force:true}); }
});

test('TSX route, resolved edges, findings, guarded rename and rollback', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'cgrx-semantic-'));
  const put = (file, value) => fs.writeFileSync(path.join(root, file), value);
  const read = file => fs.readFileSync(path.join(root, file), 'utf8');
  function run(...args) {
    return spawnSync(process.execPath, [path.join(__dirname, 'semantic.cjs'), ...args], {
      cwd: root, encoding: 'utf8'
    });
  }
  function json(...args) {
    const result = run(...args);
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout);
  }
  try {
    put('tsconfig.json', '{"compilerOptions":{"strict":true,"jsx":"preserve","target":"ES2022","paths":{"@service":["./service.ts"]}}}');
    fs.mkdirSync(path.join(root, 'app'));
    put('service.ts', 'export async function load() { return 1; }\n');
    const page = "import { load } from '@service';\nexport default async function Page() { for (const id of [1]) await load(); return null; }\n";
    put('app/page.tsx', page);
    const trace = json('trace', '/');
    assert(trace.edges.some(edge => edge.kind === 'call' && edge.awaited && edge.target?.file === 'service.ts'));
    assert(trace.findings.some(finding => finding.rule === 'await-in-loop'));
    put('contract.ts', 'export interface Service { run(): void }\nexport class Job implements Service { run() {} }\n');
    const graph = json('graph', 'contract.ts');
    assert(graph.edges.some(edge => edge.kind === 'implements' && edge.target?.line === 1));
    const symbol = json('symbol', 'contract.ts', '1', '18');
    assert(symbol.implementations.some(item => item.line === 2));
    put('react.d.ts', "declare module 'react' { export function useState(): void; }\n");
    put('hooks.tsx', "import { useState as state } from 'react';\nexport function Panel(props: { show: boolean }) { if (props.show) state(); return null; }\n");
    const framework = json('framework', 'hooks.tsx');
    assert(framework.features.some(item => item.detail === 'react:useState'));
    assert(framework.findings.some(item => item.rule === 'conditional-react-hook'));
    put('react.d.ts', read('react.d.ts') + "declare module 'react' { export function useMemo<T>(fn: () => T, deps: unknown[]): T; }");
    put('memo.tsx', "import { useMemo as memo } from 'react'; export const Panel = () => memo(() => null, [{}]);");
    assert(json('performance', 'memo.tsx').findings.some(item => item.rule === 'react-unstable-dependency'));
    const plan = json('rename', 'service.ts', '1', '23', 'fetchValue');
    assert.equal(plan.files.length, 2);
    assert.equal(read('app/page.tsx'), page);
    put('plan.json', JSON.stringify(plan));
    put('app/page.tsx', page + '// concurrent change\n');
    assert.equal(run('apply', 'plan.json').status, 1);
    assert.match(read('service.ts'), /function load/);
    put('app/page.tsx', page);
    const { journal } = json('apply', 'plan.json');
    assert.match(read('app/page.tsx'), /await fetchValue/);
    assert.match(read('service.ts'), /function fetchValue/);
    put('app/page.tsx', read('app/page.tsx') + '// later change\n');
    assert.equal(run('rollback', journal).status, 1);
    put('app/page.tsx', read('app/page.tsx').replace('// later change\n', ''));
    json('rollback', journal);
    assert.equal(read('app/page.tsx'), page);
    assert.match(read('service.ts'), /function load/);

    put('format.ts', 'export const value={a:1};\n');
    const formatted = json('format', 'format.ts');
    assert.equal(formatted.files.length, 1);
    put('format.json', JSON.stringify(formatted));
    const formatRun = json('apply', 'format.json');
    assert.match(read('format.ts'), /value = \{ a: 1 \}/);
    json('rollback', formatRun.journal);
    assert.equal(read('format.ts'), 'export const value={a:1};\n');

    put('rewrite.ts', 'export const value = 1 + 2;\n');
    const replaced = json('replace-expression', 'rewrite.ts', '1', '22', '1', '27', '3');
    put('replace.json', JSON.stringify(replaced));
    json('apply', 'replace.json');
    assert.match(read('rewrite.ts'), /value = \(3\);/);
    assert.equal(run('replace-expression', 'rewrite.ts', '1', '22', '1', '23', '1; export {}').status, 1);

    put('extract.ts', 'export function total(a: number) { return a + 1; }\n');
    const extraction = json('extract-function', 'extract.ts', '1', '43', '1', '48');
    put('extract.json', JSON.stringify(extraction));
    const extracted = json('apply', 'extract.json');
    assert.match(read('extract.ts'), /return newFunction\(/);
    json('rollback', extracted.journal);
    assert.match(read('extract.ts'), /return a \+ 1/);

    put('batch.ts', 'export const a = 1 + 2, b = 1 + 2;\n');
    const batch = json('replace-expressions', 'batch.ts', '1', '18', '1', '23', '3');
    assert.equal(batch.files[0].edits.length, 2);
    put('source.ts', 'export function answer() { return 42; }\n');
    put('target.ts', 'export const other = 1;\n');
    put('answer.ts', "import { answer } from './source'; export const result = answer();\n");
    const statements = json('move-declaration', 'source.ts', '1', '1', '1', '40', 'target.ts');
    put('statements.json', JSON.stringify(statements));
    const statementRun = json('apply', 'statements.json');
    assert.match(read('target.ts'), /function answer/);
    assert.match(read('answer.ts'), /\.\/target/);
    json('rollback', statementRun.journal);
    assert.match(read('source.ts'), /function answer/);
    put('barrel.ts', "export { answer } from './source';\n");
    put('barrel-plan.json', JSON.stringify(json('move-declaration', 'source.ts', '1', '1', '1', '40', 'target.ts')));
    assert.equal(run('apply', 'barrel-plan.json').status, 1);
    assert.match(read('source.ts'), /function answer/);

    put('signature.ts', 'function f(a: number) { return a; }\nexport const value = f(1);\n');
    const signature = json('add-parameter', 'signature.ts', '1', '10', 'extra', '0');
    put('signature.json', JSON.stringify(signature));
    json('apply', 'signature.json');
    assert.match(read('signature.ts'), /function f\(a: number, extra = 0\)/);
    assert.match(read('signature.ts'), /f\(1, 0\)/);

    put('app/card.tsx', 'export const Card = () => <div>Card</div>;\n');
    const component = json('extract-component', 'app/card.tsx', '1', '27', '1', '42');
    put('component.json', JSON.stringify(component));
    json('apply', 'component.json');
    assert.match(read('app/card.tsx'), /<ExtractedComponent \/>/);

    fs.mkdirSync(path.join(root, 'lib'));
    put('helper.ts', 'export const helper = 1;\n');
    const beforeMove = "import { helper } from './helper'; export const moved = helper;\n";
    put('moving.ts', beforeMove);
    put('consumer.ts', "export { moved } from './moving';\n");
    const move = json('move-file', 'moving.ts', 'lib/renamed.ts');
    put('move.json', JSON.stringify(move));
    put('lib/renamed.ts', 'export const collision = true;\n');
    assert.equal(run('apply', 'move.json').status, 1);
    assert.match(read('lib/renamed.ts'), /collision/);
    assert.equal(read('moving.ts'), beforeMove);
    fs.unlinkSync(path.join(root, 'lib/renamed.ts'));
    const moved = json('apply', 'move.json');
    assert.equal(fs.existsSync(path.join(root, 'moving.ts')), false);
    assert.match(read('consumer.ts'), /\.\/lib\/renamed/);
    assert.match(read('lib/renamed.ts'), /\.\.\/helper/);
    put('moving.ts', 'export const collision = true;\n');
    assert.equal(run('rollback', moved.journal).status, 1);
    assert.match(read('consumer.ts'), /\.\/lib\/renamed/);
    assert.match(read('moving.ts'), /collision/);
    fs.unlinkSync(path.join(root, 'moving.ts'));
    json('rollback', moved.journal);
    json('rollback', moved.journal);
    assert.equal(read('app/page.tsx'), page);
    assert.equal(read('moving.ts'), beforeMove);
    assert.match(read('consumer.ts'), /\.\/moving/);
    assert.equal(fs.existsSync(path.join(root, 'lib/renamed.ts')), false);

    fs.mkdirSync(path.join(root, 'node_modules/zod'), { recursive: true });
    put('node_modules/zod/index.d.ts', 'export class Schema { parse(value: unknown): string }; export function string(): Schema;');
    fs.mkdirSync(path.join(root, 'node_modules/zustand'), { recursive: true });
    put('node_modules/zustand/index.d.ts', 'export function create(): (selector: (value: string) => string) => string;');
    put('app/data.ts', [
      "import { string } from 'zod';",
      "import { create } from 'zustand';",
      'const schema = string();',
      'export const useStore = create();',
      'export const load = () => schema.parse(useStore(value => value));',
      "export async function Page() { const a = await fetch('/a'); const b = await fetch('/b'); return [a, b]; }",
    ].join('\n'));
    const features = json('framework', 'app/data.ts').features;
    assert(features.some(item => item.kind === 'zod-call' && item.detail === 'parse'));
    assert(features.some(item => item.kind === 'zustand-store-call'));
    assert(json('graph', 'app/data.ts').edges.some(item => item.kind === 'zustand-store' && item.target?.file === 'app/data.ts'));
    assert(json('performance', 'app/data.ts').findings.some(item => item.rule === 'sequential-await'));

    fs.mkdirSync(path.join(root, 'app/api'), { recursive: true });
    put('app/api/route.ts', 'export function GET() { return new Response(); }');
    put('app/request.ts', "export const request = () => fetch('/api?limit=1');");
    assert(json('graph', 'app/request.ts').edges.some(item =>
      item.kind === 'next-route-fetch' && item.target?.file === 'app/api/route.ts'));
    assert(json('framework', 'app/api/route.ts').features.some(item => item.kind === 'next-route-handler'));

    fs.mkdirSync(path.join(root, 'node_modules/@prisma/client'), { recursive: true });
    put('node_modules/@prisma/client/index.d.ts', 'export const db: { user: { findMany(options?: { cursor: number }): Promise<string[]> } };');
    put('queries.ts', "import { db } from '@prisma/client'; export const queries = [1].map(id => db.user.findMany({ cursor: id }));");
    const findings = json('performance', 'queries.ts').findings;
    assert(findings.some(item => item.rule === 'prisma-query-in-loop'));
    assert(findings.some(item => item.rule === 'prisma-unbounded-find-many'));

    put('types.ts', 'export interface User { id: number }\n');
    const field = json('add-field', 'types.ts', 'User', 'avatarUrl', 'string | null');
    put('field.json', JSON.stringify(field));
    json('apply', 'field.json');
    assert.match(read('types.ts'), /avatarUrl\?: string \| null/);
    const bad = json('add-field', 'types.ts', 'User', 'avatar', 'MissingType');
    put('bad.json', JSON.stringify(bad));
    const rejected = run('apply', 'bad.json');
    assert.equal(rejected.status, 1);
    assert.match(rejected.stderr, /TS2304/);
    assert.doesNotMatch(read('types.ts'), /avatar\?:/);

    put('capture.ts', 'function original() {}\nfunction call() { const taken = () => {}; original(); }\n');
    assert.match(run('rename', 'capture.ts', '1', '10', 'taken').stderr, /already occurs/);
    put('imports.ts', "import { load } from './service';\nimport './types';\nexport const value = 1;\n");
    const imports = json('organize-imports', 'imports.ts');
    put('imports.json', JSON.stringify(imports));
    json('apply', 'imports.json');
    assert.equal(read('imports.ts'), "import './types';\nexport const value = 1;\n");
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('transaction validates all files before writing and excludes symlinks', () => {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'cgrx-semantic-tx-')));
  const hash = value => createHash('sha256').update(value).digest('hex');
  try {
    fs.writeFileSync(path.join(root, 'first.ts'), 'original');
    fs.symlinkSync('first.ts', path.join(root, 'second.ts'));
    const edit = { before: 'original', after: 'replacement', sha256: hash('original'), resultSha256: hash('replacement') };
    assert.throws(() => transact(root, [{ ...edit, file: 'first.ts' }, { ...edit, file: 'second.ts' }]), /regular/);
    assert.equal(fs.readFileSync(path.join(root, 'first.ts'), 'utf8'), 'original');
    assert.deepEqual(fs.readdirSync(root).sort(), ['first.ts', 'second.ts']);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('links compiler-selected targets, bounded flows and framework boundaries across projects', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'semantic-graph-'));
  function put(file, content) {
    const absolute = path.join(root, file);
    fs.mkdirSync(path.dirname(absolute), { recursive: true });
    fs.writeFileSync(absolute, content);
  }
  function run(...args) {
    const result = spawnSync(process.execPath, [path.join(__dirname, 'semantic.cjs'), ...args], {
      cwd: root, encoding: 'utf8',
    });
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout);
  }
  try {
    put('tsconfig.json', '{"files":[],"references":[{"path":"web"},{"path":"service"}]}');
    put('web/tsconfig.json', '{"compilerOptions":{"strict":true,"jsx":"preserve","target":"ES2022"}}');
    put('service/tsconfig.json', '{"compilerOptions":{"strict":true,"target":"ES2022"}}');
    put('web/package.json', '{"dependencies":{"next":"*","tailwindcss":"*","zod":"*"}}');
    put('web/modules.d.ts', [
      'declare module "zod" { export const z: { string(): { parse(value: unknown): string } }; }',
      'declare module "react" { export function useEffect(effect: () => void | (() => void), deps: unknown[]): void }',
      'declare namespace JSX { interface IntrinsicElements { div: { className: string }; } }',
    ].join('\n'));
    put('web/app/layout.tsx', 'import { client } from "./client"; export default () => client;');
    put('web/app/client.ts', '"use client"; export const client = true;');
    put('web/app/page.tsx', [
      '"use client";',
      'import { client } from "./client";',
      'import { useEffect as effect } from "react";',
      'import { z as schema } from "zod";',
      'interface A { run(value: number): number }',
      'class B implements A { run(value: number) { return value; } }',
      'function narrow(receiver: A) { return receiver.run(1); }',
      'const receiver = new B();',
      'const aliases = { one: (value: number) => value, two: (value: number) => value + 1 };',
      'export function choose(key: keyof typeof aliases, opaque: any) {',
      '  const value = receiver.run(1);',
      '  opaque.run(value);',
      '  let local = value; local = value + 1; void local;',
      '  return aliases[key](value);',
      '}',
      'export function Page() {',
      '  fetch("/api/users", { method: "POST" });',
      '  fetch("/api/users", { method: "DELETE" });',
      '  effect(() => { void client; return () => {}; }, []);',
      '  schema.string().parse("ok");',
      '  return <div className="flex items-center" />;',
      '}',
      'export function fake(fetch: typeof globalThis.fetch) { fetch("/api/users"); }',
    ].join('\n'));
    put('service/node_modules/@prisma/client/index.d.ts', 'export class PrismaClient { user: { findMany(): unknown } }');
    put('service/prisma/schema.prisma', 'model User {\n  id Int @id\n  @@map("users")\n}\n');
    put('service/prisma/migrations/20260101_init/migration.sql', 'CREATE TABLE "users" (id integer);');
    put('service/app/api/users/route.ts', 'import { PrismaClient } from "@prisma/client";\nconst db = new PrismaClient();\nexport function POST() { return db.user.findMany(); }\nexport function GET() { return []; }');
    put('native/App.swift', 'import SwiftUI\nstruct Home: View {\n  var body: some View { Text("Home") }\n  @State var count = 0\n}\n@_cdecl("native_open")\nfunc openNative() {}\n// @State var fake = 0\n');
    put('native/Processor.cpp', '#include <juce_audio_processors/juce_audio_processors.h>\nextern "C" void native_open();\nclass Effect : public juce::AudioProcessor {\n void processBlock(juce::AudioBuffer<float>&, juce::MidiBuffer&) override {}\n void processBlock(int) {}\n};\n// void processBlock(int) override {}\n');

    put('web/base.ts', 'export interface Sink<T> { send(x:T):void }\nexport class Base { flush() {} }');
    put('web/child.ts', 'import { Base, Sink } from "./base";\n' +
      'class Child extends Base implements Sink<string> { send(x:string) {} override flush() {} }\n' +
      'class Invalid implements Sink<string> { send(x:number) {} }\nclass Unrelated { send(x:string) {} }');
    const graph = run('graph');
    assert.deepEqual(graph.projects, ['tsconfig.json', 'web/tsconfig.json', 'service/tsconfig.json']);
    const members = graph.edges.filter(e=>e.source.file==='web/child.ts' && e.kind.endsWith('-member'));
    assert.deepEqual(members.map(e=>[e.kind,e.detail,e.target.file]).sort(), [
      ['implements-member','send','web/base.ts'], ['overrides-member','flush','web/base.ts']
    ]);
    const edge = (kind, detail) => graph.edges.find(item => item.kind === kind && item.detail === detail);
    assert.equal(edge('call', 'receiver.run').dispatch.receiverType, 'A'); // First call has interface receiver.
    assert.equal(edge('call', 'receiver.run').dispatch.runtime, 'unknown');
    assert.ok(graph.edges.some(item => item.kind === 'call' && item.detail === 'receiver.run'
      && item.dispatch.receiverType === 'B' && item.dispatch.runtime === 'unknown'));
    assert.equal(edge('call', 'opaque.run').target, null);
    assert.equal(graph.edges.filter(item => item.kind === 'dispatch-candidate' && item.detail === 'aliases[key]').length, 2);
    assert.ok(graph.edges.some(item => item.kind === 'argument-flow' && item.detail === 'value'));
    assert.ok(graph.edges.some(item => item.kind === 'return-flow' && item.detail === 'value'));
    assert.ok(edge('assignment-flow', 'local'));
    assert.ok(edge('next-client-boundary', 'use client'));
    assert.equal(edge('next-route-fetch', '/api/users').target.line, 3);
    assert.equal(graph.edges.filter(item => item.kind === 'next-route-fetch').length, 1);
    assert.equal(edge('prisma-model', 'User').target.file, 'service/prisma/schema.prisma');
    assert.equal(edge('postgres-table', 'users').target.file, 'service/prisma/migrations/20260101_init/migration.sql');
    assert.equal(edge('native-c-abi', 'native_open').target.file, 'native/App.swift');

    const trace = run('trace', '/');
    assert.ok(trace.edges.some(item => item.kind === 'postgres-table'));
    const framework = run('framework');
    for (const kind of ['tailwind-class-attribute', 'zod-validation', 'swiftui-state', 'juce-audio-callback', 'react-effect-cleanup']) {
      assert.equal(framework.features.filter(item => item.kind === kind).length, 1, kind);
    }
    assert.ok(run('--project', 'web/tsconfig.json', '--project', 'service/tsconfig.json', 'graph').files.includes('service/app/api/users/route.ts'));
    assert.ok(run('framework', 'native/App.swift').features.every(item => item.file === 'native/App.swift'));
    fs.unlinkSync(path.join(root, 'tsconfig.json'));
    const native = run('framework', 'native/App.swift');
    assert.equal(native.typescript, null);
    assert.deepEqual(native.projects, []);
    assert.deepEqual(native.features.map(item => item.kind), ['swiftui-view', 'swiftui-state', 'swift-c-export']);
    put('native/Unrecognized.swift', 'import Foundation\nstruct Storage {}');
    assert.deepEqual(run('framework', 'native/Unrecognized.swift').features, []);
    assert.deepEqual(run('graph', 'native/Unrecognized.swift').edges, []);
    assert.ok(!run('framework').files.includes('native/Unrecognized.swift'));
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
