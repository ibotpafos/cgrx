const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const script = path.join(__dirname, 'semantic-review.cjs');

test('compares the Git base to staged, unstaged, deleted and untracked TypeScript', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'semantic-review-'));
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' });
  const put = (file, content) => fs.writeFileSync(path.join(root, file), content);
  const review = (project = 'tsconfig.json') => {
    const status = git('status', '--porcelain=v1', '-uall');
    const result = JSON.parse(execFileSync(process.execPath, [
      script, '--root', root, '--project', project, '--base', 'HEAD',
    ], { encoding: 'utf8' }));
    assert.equal(git('status', '--porcelain=v1', '-uall'), status);
    return result;
  };

  try {
    git('init', '-q');
    put('tsconfig.json', '{"compilerOptions":{"strict":true},"include":["**/*.ts"]}');
    put('api.ts', 'export const value = (): number => 1;');
    put('barrel.ts', 'export { value } from "./api";');
    put('api.test.ts', 'import { value } from "./barrel"; export const result: number = value();');
    put('unrelated.test.ts', 'export const unrelated = true;');
    put('gone.ts', 'export const gone = true;');
    put('old-error.ts', 'export const old: number = "broken";');
    git('add', '.');
    git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', '-c',
      'commit.gpgsign=false', 'commit', '-qm', 'Fixture baseline');

    put('api.ts', 'export const value = (): string => "new";');
    git('add', 'api.ts');
    put('old-error.ts', '\n\nexport const old: number = "broken";');
    fs.unlinkSync(path.join(root, 'gone.ts'));
    put('new.spec.ts', 'export const added: boolean = true; try { void 0 } catch {}');

    const result = review();
    assert.equal(result.incomplete, false);
    assert.deepEqual(result.review.removedExports,[{file:'gone.ts',symbol:'gone'}]);
    assert.deepEqual(result.review.emptyCatchIncrease,[{file:'new.spec.ts',count:1}]);
    assert.deepEqual(result.review.samePrintedSource,['old-error.ts']);
    assert.deepEqual(result.tests.selected, ['api.test.ts', 'new.spec.ts']);
    assert.equal(result.tests.recommendation, 'selected');
    assert.deepEqual(result.diagnostics.added.map(d => [d.file, d.code]), [['api.test.ts', 2322]]);
    assert.equal(result.diagnostics.removed.length, 0);
    for (const [file, kind] of [['api.ts', 'changed'], ['gone.ts', 'removed'], ['new.spec.ts', 'added']]) {
      assert.equal(result.contracts.find(c => c.file === file)?.kind, kind);
    }

    put('barrel.ts', 'export { value } from "./missing";');
    put('extra.config.json', '{}');
    const incomplete = review();
    assert.equal(incomplete.incomplete, true);
    assert.equal(incomplete.tests.recommendation, 'full');
    assert.ok(incomplete.reasons.some(reason => reason.includes('./missing')));

    const missing = review('absent.json');
    assert.equal(missing.incomplete, true);
    assert.equal(missing.tests.recommendation, 'full');
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('reports changed behavior and added race, resource and SQL evidence without executing code', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'semantic-review-behavior-'));
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' });
  function put(file, content) {
    const absolute = path.join(root, file);
    fs.mkdirSync(path.dirname(absolute), { recursive: true });
    fs.writeFileSync(absolute, content);
  }
  const timer = 'const timer = setInterval(() => {}, 1);';
  try {
    git('init', '-q');
    put('tsconfig.json', '{"files":[],"references":[{"path":"src"},{"path":"client"}]}');
    put('src/tsconfig.json', '{"compilerOptions":{"strict":true,"target":"ES2022","composite":true,"rootDir":".","outDir":"../.generated"}}');
    put('client/tsconfig.json', '{"compilerOptions":{"strict":true,"target":"ES2022"},"references":[{"path":"../src"}]}');
    put('client/page.test.ts', 'import { update } from "../src/app"; void update;');
    put('src/modules.d.ts', 'declare module "node:fs/promises" { export function open(path: string): Promise<{ close(): Promise<void>; readFile(): Promise<string> }>; }');
    put('src/app.ts', [
      'import { open as openFile } from "node:fs/promises";',
      'let count = 0;',
      'export async function update() { await Promise.resolve(); const previous = count; count = previous + 1; }',
      'export function schedule() { ' + timer + ' clearInterval(timer); }',
      'export function stable() { return 1; }',
      'export function settings(retries = 1) { return retries; }',
      'export async function read() { const file = await openFile("file"); await file.readFile(); await file.close(); }',
      'export function balanced() { ' + timer + ' clearInterval(timer); }',
    ].join('\n'));
    put('src/app.test.ts', 'import { update } from "./app"; void update;');
    put('prisma/migrations/01_init/migration.sql', 'CREATE TABLE users (id integer, email text);');
    git('add', '.');
    git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', '-c',
      'commit.gpgsign=false', 'commit', '-qm', 'Fixture baseline');
    put('src/app.ts', [
      'import { open as openFile } from "node:fs/promises";',
      'let count = 0;',
      'export async function update() { await Promise.resolve(); const previous = count; await Promise.resolve(); count = previous + 1; }',
      'export function schedule() { ' + timer + ' }',
      'export function stable() { /* changed comment */ return 1; }',
      'export function settings(retries = 2) { return retries; }',
      'export async function read() { const file = await openFile("file"); await file.readFile(); }',
      'export async function returnHandle() { const file = await openFile("file"); return file; }',
      'export function balanced() { ' + timer + ' clearInterval(timer); }',
      'export function fake(setInterval: () => void) { setInterval(); }',
      'export async function local() { let n = 0; const old = n; await Promise.resolve(); n = old + 1; }',
    ].join('\n'));
    const migration = 'prisma/migrations/02_remove/migration.sql';
    put(migration, [
      '-- DROP TABLE ignored;',
      'ALTER TABLE users DROP COLUMN email;',
      "SELECT 'DROP TABLE also_ignored';",
      'DO $$ BEGIN RAISE NOTICE \'DROP TABLE body\'; END $$;',
    ].join('\n'));
    const report = JSON.parse(execFileSync(process.execPath, [
      script, '--root', root, '--base', 'HEAD',
    ], { encoding: 'utf8' }));
    assert.deepEqual(report.projects, ['tsconfig.json', 'src/tsconfig.json', 'client/tsconfig.json']);
    assert.deepEqual(report.tests.selected, ['client/page.test.ts', 'src/app.test.ts']);
    assert.deepEqual(report.review.behaviorChanges.filter(item => item.kind === 'changed').map(item => item.symbol), ['read', 'schedule', 'settings', 'update']);
    const byRule = Object.fromEntries(report.review.risks.map(item => [item.rule, item]));
    assert.equal(report.review.risks.length, 4);
    assert.equal(byRule['shared-state-across-await'].symbol, 'update');
    assert.equal(byRule['shared-state-across-await'].evidence.length, 3);
    assert.deepEqual(report.review.risks.filter(risk => risk.rule === 'resource-without-release').map(risk => risk.symbol), ['schedule', 'read']);
    assert.equal(byRule['resource-without-release'].evidence.length, 2);
    assert.equal(byRule['sql-drop-column'].evidence[0].file, migration);
    assert.equal(byRule['sql-drop-column'].evidence[0].line, 2);
    assert.ok(report.review.risks.every(item => item.verified === false && item.confidence === 'heuristic'));
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
