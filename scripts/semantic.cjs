const fs = require('node:fs');
const path = require('node:path');
const { createRequire } = require('node:module');
const { isDeepStrictEqual } = require('node:util');
const { createHash } = require('node:crypto');
const { transact, editablePath } = require('./semantic-transaction.cjs');

const digest = text => createHash('sha256').update(text).digest('hex');
const fail = message => { throw new Error(message); };
const sourceExtension = /\.(?:[cm]?ts|tsx)$/i;
const editOps = ['rename', 'add-field', 'organize-imports', 'format', 'replace-expression',
  'extract-function', 'extract-component', 'add-parameter', 'move-file', 'move-declaration', 'replace-expressions'];
const usage = 'semantic [--root DIR] [--project TSCONFIG ...] <graph [FILE]|symbol FILE LINE COLUMN|framework [FILE]|performance [FILE]|trace ROUTE|rename FILE LINE COLUMN NAME|add-field FILE INTERFACE FIELD TYPE|organize-imports FILE|format FILE|replace-expression FILE LINE COLUMN END_LINE END_COLUMN EXPRESSION|replace-expressions FILE LINE COLUMN END_LINE END_COLUMN EXPRESSION|move-declaration FILE LINE COLUMN END_LINE END_COLUMN DESTINATION|extract-function FILE LINE COLUMN END_LINE END_COLUMN|extract-component FILE LINE COLUMN END_LINE END_COLUMN|add-parameter FILE LINE COLUMN NAME LITERAL|move-file FILE DESTINATION|apply PLAN|rollback JOURNAL>';

function loadTypeScript(root, config) {
  const compatible = ts => ts?.sys && ts.createLanguageService && ts.OrganizeImportsMode?.RemoveUnused;
  if (process.env.CGRX_TYPESCRIPT) {
    const ts = require(path.resolve(process.env.CGRX_TYPESCRIPT));
    if (compatible(ts)) return ts;
    fail('CGRX_TYPESCRIPT must point to a TypeScript package exposing the JavaScript Compiler and Language Service APIs.');
  }
  for (const dir of [path.dirname(config), root, __dirname]) {
    const localRequire = createRequire(path.join(dir, 'package.json'));
    let resolved;
    try { resolved = localRequire.resolve('typescript'); }
    catch (error) { if (error.code !== 'MODULE_NOT_FOUND') throw error; }
    if (resolved) {
      const ts = localRequire(resolved);
      if (compatible(ts)) return ts;
    }
  }
  fail('No compatible TypeScript Compiler API found. Set CGRX_TYPESCRIPT to an existing TypeScript package or lib/typescript.js.');
}

function openProject(root, config, overlay = new Map(), compiler, move, originalRoots, allowReferences = false) {
  const ts = compiler ?? loadTypeScript(root, config);
  const read = ts.readConfigFile(config, ts.sys.readFile);
  if (read.error) fail(ts.flattenDiagnosticMessageText(read.error.messageText, '\n'));
  const hostFiles = {
    ...ts.sys,
    fileExists: file => overlay.has(path.resolve(file)) ? overlay.get(path.resolve(file)) !== undefined : ts.sys.fileExists(file),
    readFile: file => overlay.has(path.resolve(file)) ? overlay.get(path.resolve(file)) : ts.sys.readFile(file),
  };
  if (move) {
    const [from, to] = move;
    if (!ts.matchFiles || !ts.sys.getAccessibleFileSystemEntries) fail('Compiler cannot validate the moved project layout.');
    hostFiles.readDirectory = (dir, extensions, excludes, includes, depth) => ts.matchFiles(
      dir, extensions, excludes, includes, ts.sys.useCaseSensitiveFileNames, ts.sys.getCurrentDirectory(), depth,
      folder => {
        const entries = ts.sys.getAccessibleFileSystemEntries(folder);
        let files = entries.files.filter(name => path.resolve(folder, name) !== from);
        if (path.resolve(folder) === path.dirname(to)) files = [...files, path.basename(to)];
        return { ...entries, files };
      }, ts.sys.realpath,
    );
  }
  const parsed = ts.parseJsonConfigFileContent(read.config, hostFiles, path.dirname(config), {}, config);
  if (move && (parsed.fileNames.includes(move[0])
    || (originalRoots.includes(move[0]) && !parsed.fileNames.includes(move[1])))) {
    fail('The configured root files do not follow this move.');
  }
  const error = parsed.errors.find(item => item.category === ts.DiagnosticCategory.Error);
  if (error) fail(ts.flattenDiagnosticMessageText(error.messageText, '\n'));
  const host = {
    ...hostFiles,
    useCaseSensitiveFileNames: () => ts.sys.useCaseSensitiveFileNames,
    getCompilationSettings: () => parsed.options,
    getProjectReferences: () => parsed.projectReferences,
    useSourceOfProjectReferenceRedirect: () => allowReferences,
    getCurrentDirectory: () => root,
    getDefaultLibFileName: options => ts.getDefaultLibFilePath(options),
    getScriptFileNames: () => parsed.fileNames,
    getScriptVersion: () => '0',
    getScriptSnapshot(file) {
      const value = hostFiles.readFile(file);
      return value === undefined ? undefined : ts.ScriptSnapshot.fromString(value);
    },
  };
  const service = ts.createLanguageService(host);
  const program = service.getProgram();
  const relative = file => path.relative(root, file).split(path.sep).join('/');
  const inside = file => {
    const name = relative(file);
    return name && name !== '..' && !name.startsWith('../') && !path.isAbsolute(name)
      && !name.split('/').includes('node_modules');
  };
  const files = program.getSourceFiles().filter(file => inside(file.fileName)
    && (sourceExtension.test(file.fileName) || allowReferences && /\.[cm]?jsx?$/i.test(file.fileName)) && !file.isDeclarationFile);
  if (!files.length && !(allowReferences && parsed.projectReferences?.length)) {
    fail('No TS/TSX source files in this project scope. Choose a leaf tsconfig with --project.');
  }
  const checker = program.getTypeChecker();
  function locate(node) {
    const source = node.getSourceFile();
    const pos = source.getLineAndCharacterOfPosition(node.getStart(source));
    return { file: relative(source.fileName), line: pos.line + 1, column: pos.character + 1 };
  }
  function file(name) {
    return files.find(item => path.resolve(item.fileName) === path.resolve(root, name))
      ?? fail(`File is outside the configured TS/TSX sources: ${name}`);
  }
  return { ts, root, config, relative, inside, service, program, checker, files, locate, file, references: parsed.projectReferences ?? [] };
}

function walk(ts, node, visit) {
  visit(node);
  ts.forEachChild(node, child => { walk(ts, child, visit); });
}

function directives(ts, node) {
  const values = [];
  for (const statement of node?.statements ?? []) {
    if (!ts.isExpressionStatement(statement) || !ts.isStringLiteral(statement.expression)) break;
    values.push(statement.expression.text);
  }
  return values;
}

function openWorkspace(root, configs) {
  const projects = new Map();
  const sources = new Map();
  const pending = configs.map(file => path.resolve(root, file));
  while (pending.length) {
    const config = fs.realpathSync(pending.shift());
    const relative = path.relative(root, config);
    if (!relative || relative === '..' || relative.startsWith('..' + path.sep)) fail('Analysis project must be within --root.');
    if (projects.has(config)) continue;
    const project = openProject(root, config, undefined, undefined, undefined, undefined, true);
    projects.set(config, project);
    const roots = new Set(project.program.getRootFileNames().map(file => path.resolve(file)));
    for (const source of project.files) {
      const file = project.relative(source.fileName);
      const contexts = sources.get(file) ?? [];
      const own = roots.has(path.resolve(source.fileName));
      contexts.push({ project, source, own, route: routeInfo(file, project.relative(path.dirname(config))) });
      sources.set(file, contexts);
    }
    pending.push(...project.references.map(project.ts.resolveProjectReferencePath));
  }
  // Prefer programs that list a file as a root, while retaining distinct compiler contexts.
  for (const [file, entries] of sources) {
    if (entries.some(entry => entry.own)) sources.set(file, entries.filter(entry => entry.own));
  }
  const workspace = { root, projects: [...projects.values()], sources, routes: new Map() };
  for (const entries of sources.values()) {
    for (const entry of entries) {
      if (entry.route?.kind !== 'route' || entry.route.route.includes('[')) continue;
      const endpoints = workspace.routes.get(entry.route.route) ?? new Map();
      endpoints.set(entry.source.fileName, entry);
      workspace.routes.set(entry.route.route, endpoints);
    }
  }
  return workspace;
}

function routeTarget(workspace, pathname, method) {
  const endpoints = workspace.routes.get(pathname);
  if (endpoints?.size !== 1) return;
  const { project: { ts, checker, locate }, source } = endpoints.values().next().value;
  const module = checker.getSymbolAtLocation(source);
  const target = module && checker.getExportsOfModule(module).find(symbol => symbol.name === method);
  const declaration = target?.valueDeclaration;
  if (declaration && (ts.isFunctionDeclaration(declaration) && declaration.body
    || ts.isVariableDeclaration(declaration) && declaration.initializer
      && (ts.isArrowFunction(declaration.initializer) || ts.isFunctionExpression(declaration.initializer)))) {
    return locate(declaration);
  }
}

function indexAssets(workspace, requested) {
  const { root } = workspace;
  const files = new Set(), edges = new Map(), features = new Map(), models = [], tables = [], skipped = [];
  const exports = new Map(), imports = [];
  const extensions = new Set(['.prisma', '.sql', '.swift', '.c', '.cc', '.cpp', '.cxx', '.h', '.hpp', '.mm', '.css']);
  function* assetFiles(directory) {
    for (const entry of fs.readdirSync(directory, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
      if (entry.name.startsWith('.')) continue;
      const absolute = path.join(directory, entry.name);
      if (entry.isDirectory()) {
        if (!['node_modules', 'dist', 'build', 'coverage', 'vendor', 'target'].includes(entry.name)) yield* assetFiles(absolute);
      } else if (extensions.has(path.extname(entry.name))) {
        yield absolute;
      }
    }
  }
  for (const absolute of assetFiles(root)) {
    const file = path.relative(root, absolute).split(path.sep).join('/');
    const stat = fs.lstatSync(absolute, { throwIfNoEntry: false });
    if (!stat?.isFile() || stat.size > 1024 * 1024) {
      skipped.push(file);
      continue;
    }
    const raw = fs.readFileSync(absolute, 'utf8');
    const locate = offset => ({
      file, line: raw.slice(0, offset).split('\n').length, column: offset - raw.lastIndexOf('\n', offset - 1),
    });
    const add = (kind, match, detail = match[1]) => {
      if (!features.has(file)) features.set(file, []);
      features.get(file).push({ kind, ...locate(match.index), detail, confidence: 'heuristic' });
    };
    // Preserve offsets and keep literal bodies out of the declaration matchers.
    const mask = value => value.replace(/[^\r\n]/g, ' ');
    const comments = /\/\*[\s\S]*?\*\/|\/\/[^\r\n]*/;
    const tokens = new RegExp(`"(?:\\\\.|[^"\\\\])*"|'(?:\\\\.|[^'\\\\])*'|${comments.source}`, 'g');
    const code = raw.replace(tokens, value => value.startsWith('/') ? mask(value) : value);
    const syntax = raw.replace(tokens, mask);
    if (file.endsWith('.prisma')) {
      for (const model of syntax.matchAll(/^\s*model\s+(\w+)\s*\{[^}]*\}/gm)) {
        const offset = model.index + model[0].indexOf('model');
        const body = code.slice(model.index, model.index + model[0].length);
        const mapped = /^\s*@@map\("([^"\\]+)"\)/m.exec(body);
        const schema = /^\s*@@schema\("([^"\\]+)"\)/m.exec(body)?.[1];
        const namespace = !body.includes('@@schema') || schema;
        const table = namespace && (!body.includes('@@map') || mapped) ? mapped?.[1] ?? model[1] : undefined;
        models.push({ name: model[1], table, schema, location: locate(offset) });
        add('prisma-model-declaration', { ...model, index: offset }, model[1]);
      }
    } else if (file.endsWith('.sql') && /(?:^|\/)migrations\//.test(file)) {
      // shortcut: recognizes leading CREATE TABLE statements, use a PostgreSQL parser for arbitrary DDL.
      const id = '"(?:[^"]|"")+"|[a-zA-Z_][\\w$]*';
      const create = new RegExp(`^([ \\t]*)CREATE\\s+TABLE\\s+(?:IF\\s+NOT\\s+EXISTS\\s+)?(?:(${id})\\s*\\.\\s*)?(${id})(?=\\s|\\()`, 'i');
      const sqlTokens = /--[^\r\n]*|\/\*[\s\S]*?\*\/|'(?:''|[^'])*'|"(?:""|[^"])*"|(?<dollar>\$(?:[a-zA-Z_]\w*)?\$)[\s\S]*?\k<dollar>/g;
      const clean = raw.replace(sqlTokens, value => value.startsWith('"') ? value : mask(value));
      const decode = value => value?.startsWith('"') ? value.slice(1, -1).replaceAll('""', '"') : value?.toLowerCase();
      for (const line of clean.matchAll(/^.*$/gm)) {
        const match = create.exec(line[0]);
        if (!match) continue;
        const index = line.index + match[1].length;
        const name = decode(match[3]);
        tables.push({ name, schema: decode(match[2]), location: locate(index) });
        add('postgres-table-declaration', { index }, name);
      }
    } else if (file.endsWith('.swift')) {
      if (/^\s*import\s+SwiftUI\b/m.test(syntax)) {
        for (const match of syntax.matchAll(/\bstruct\s+(\w+)\s*:\s*(?:SwiftUI\.)?View\b/g)) add('swiftui-view', match);
        for (const match of syntax.matchAll(/@(StateObject|ObservedObject|EnvironmentObject|Environment|State|Binding|Bindable)\b/g)) {
          add('swiftui-state', match);
        }
      }
      for (const match of code.matchAll(/^[ \t]*@_cdecl\(\s*"([A-Za-z_]\w*)"\s*\)\s*\n?\s*(?:(?:public|internal)\s+)?func\b/gm)) {
        const targets = exports.get(match[1]) ?? [];
        targets.push(locate(match.index));
        exports.set(match[1], targets);
        add('swift-c-export', match);
      }
    } else if (file.endsWith('.css')) {
      for (const match of code.matchAll(/^[ \t]*(?:@import\s+["']tailwindcss["']|@tailwind\s+(?:base|components|utilities))\s*;/gm)) {
        add('tailwind-css-entry', match, match[0].trim());
      }
    } else {
      for (const match of code.matchAll(/^[ \t]*extern\s+"C"\s+[\w:*&\s]+?\b([A-Za-z_]\w*)\s*\(/gm)) {
        imports.push({ detail: match[1], source: locate(match.index) });
      }
      if (/\bjuce::(?:AudioProcessor|AudioAppComponent|AudioProcessorEditor)\b/.test(syntax)
          || /^[ \t]*#\s*include\s+[<"](?:JuceHeader\.h|juce_\w+\/)/m.test(code)) {
        for (const match of syntax.matchAll(/\b(processBlock|processBlockBypassed|getNextAudioBlock)\s*\([^;{}]*?\)\s*(?:noexcept\s*)?override\b/g)) {
          add('juce-audio-callback', match);
        }
      }
    }
    if (features.has(file) || requested === file) files.add(file);
  }
  for (const { detail, source } of imports) {
    const targets = exports.get(detail);
    if (targets?.length !== 1) continue;
    files.add(source.file);
    if (!edges.has(source.file)) edges.set(source.file, []);
    edges.get(source.file).push({ kind: 'native-c-abi', source, target: targets[0], detail, confidence: 'heuristic' });
  }
  return { files, edges, features, models, tables, coverage: { skippedAssets: skipped } };
}

function fetchMethod(ts, node) {
  const options = node.arguments[1];
  if (!options) return 'GET';
  if (!ts.isObjectLiteralExpression(options)) return;
  let method = 'GET';
  for (const property of options.properties) {
    const key = property.name;
    if (!key || ts.isComputedPropertyName(key)) return;
    if (key.text !== 'method') continue;
    if (!ts.isPropertyAssignment(property) || !ts.isStringLiteralLike(property.initializer)) return;
    method = property.initializer.text.toUpperCase();
  }
  return /^(GET|HEAD|POST|PUT|DELETE|PATCH|OPTIONS)$/.test(method) ? method : undefined;
}

function hasDependency(workspace, file, dependency) {
  const { root } = workspace;
  const cache = workspace.manifests ??= new Map();
  for (let dir = path.dirname(file); ; dir = path.dirname(dir)) {
    if (!cache.has(dir)) {
      const manifest = path.join(dir, 'package.json');
      let json;
      try { json = JSON.parse(fs.readFileSync(manifest, 'utf8')); }
      catch (error) {
        if (error.code !== 'ENOENT' && !(error instanceof SyntaxError)) throw error;
      }
      cache.set(dir, json);
    }
    const manifest = cache.get(dir);
    if (['dependencies', 'devDependencies', 'peerDependencies'].some(name => Object.hasOwn(manifest?.[name] ?? {}, dependency))) return true;
    if (dir === root || dir === path.dirname(dir)) return false;
  }
}

function analyze(project, source, relations, frameworks, performance, workspace, route) {
  const { ts, checker, locate, relative } = project;
  const edges = [];
  const findings = [];
  const features = [];
  const seen = new Set();
  function symbol(node, resolveAlias = true) {
    const value = node && checker.getSymbolAtLocation(node);
    return resolveAlias && value && value.flags & ts.SymbolFlags.Alias
      ? checker.getAliasedSymbol(value) : value;
  }
  function edge(kind, node, declarations, detail, confidence = 'compiler', evidence = {}) {
    for (const declaration of declarations?.length ? declarations : [null]) {
      const target = declaration && (declaration.getSourceFile ? locate(declaration) : declaration);
      const record = { kind, source: locate(node), target, detail, confidence: target ? confidence : 'unresolved', ...evidence };
      const key = JSON.stringify(record);
      if (!seen.has(key)) edges.push(record);
      seen.add(key);
    }
  }
  const feature = (kind, node, detail, confidence = 'syntax') => features.push({ kind, ...locate(node), detail, confidence });
  const finding = (rule, node, reason) => findings.push({
    rule, ...locate(node), severity: 'info', confidence: 'heuristic', verified: false, reason,
  });
  const imported = new Map();
  for (const statement of source.statements) {
    if (!ts.isImportDeclaration(statement) || !ts.isStringLiteral(statement.moduleSpecifier)) continue;
    const module = statement.moduleSpecifier.text;
    const clause = statement.importClause;
    const bindings = clause?.namedBindings;
    if (clause?.name) imported.set(symbol(clause.name, false), { module, name: 'default' });
    if (bindings && ts.isNamespaceImport(bindings)) imported.set(symbol(bindings.name, false), { module, name: '*' });
    if (bindings && ts.isNamedImports(bindings)) {
      for (const item of bindings.elements) {
        imported.set(symbol(item.name, false), { module, name: (item.propertyName ?? item.name).text });
      }
    }
  }
  function importedCall(expr) {
    if (ts.isIdentifier(expr)) return imported.get(symbol(expr, false));
    if (ts.isPropertyAccessExpression(expr)) {
      const binding = imported.get(symbol(expr.expression, false));
      if (binding?.name === '*' || binding?.name === 'default') return { module: binding.module, name: expr.name.text };
    }
  }
  function moduleOf(declaration) {
    return declaration?.getSourceFile().fileName.replaceAll('\\', '/')
      .match(/(?:^|\/)node_modules\/((?:@[^/]+\/)?[^/]+)\//g)?.at(-1)?.split('node_modules/')[1].slice(0, -1);
  }
  function importedOrigin(expression, visited = new Set()) {
    if (!expression || visited.has(expression) || visited.size >= 16) return;
    visited.add(expression);
    expression = ts.skipParentheses(expression);
    const binding = importedCall(expression);
    if (binding) return binding;
    if (ts.isCallExpression(expression) || ts.isPropertyAccessExpression(expression)) {
      return importedOrigin(expression.expression, visited);
    }
    const declaration = ts.isIdentifier(expression) && symbol(expression)?.valueDeclaration;
    if (declaration && ts.isVariableDeclaration(declaration) && declaration.parent.flags & ts.NodeFlags.Const) {
      return importedOrigin(declaration.initializer, visited);
    }
  }
  function typeText(type) {
    return checker.typeToString(type, source);
  }
  function describeCall(node, declaration) {
    const callable = ts.skipParentheses(node.expression);
    const member = ts.isPropertyAccessExpression(callable) || ts.isElementAccessExpression(callable);
    const receiver = member ? checker.getTypeAtLocation(callable.expression) : undefined;
    const type = checker.getTypeAtLocation(callable);
    const binding = ts.isIdentifier(callable) && symbol(callable)?.valueDeclaration;
    const stable = declaration && (callable === declaration && ts.isFunctionExpression(callable)
      || callable === declaration && ts.isArrowFunction(callable)
      || binding && ts.isVariableDeclaration(binding) && binding.parent.flags & ts.NodeFlags.Const
        && binding.initializer === declaration);
    const dispatch = {
      kind: ts.isElementAccessExpression(callable) ? 'indexed' : member ? 'member' : 'direct',
      expressionType: typeText(type),
      resultType: typeText(checker.getTypeAtLocation(node)),
      ...(receiver && { receiverType: typeText(receiver) }),
      runtime: stable ? 'static-target' : 'unknown',
    };
    if (type.flags & (ts.TypeFlags.Any | ts.TypeFlags.Unknown) || receiver?.flags & (ts.TypeFlags.Any | ts.TypeFlags.Unknown)) {
      return { dispatch, candidates: [], target: undefined };
    }
    const key = ts.isElementAccessExpression(callable) ? checker.getTypeAtLocation(callable.argumentExpression) : undefined;
    const keys = key?.isUnion() ? key.types : key ? [key] : [];
    const receivers = receiver?.isUnion() ? receiver.types : receiver ? [receiver] : [];
    const candidates = new Set();
    if (member && (keys.length > 1 || receivers.length > 1 || !declaration)) {
      // shortcut: skip large union products, expand only when there is a specific consumer for them.
      if ((keys.length || 1) * receivers.length <= 16) {
        const names = key ? keys.filter(item => item.isStringLiteral() || item.isNumberLiteral()).map(item => String(item.value)) : [callable.name.text];
        for (const owner of receivers) {
          for (const name of names) {
            const property = checker.getPropertyOfType(owner, name);
            if (!property) continue;
            const kind = ts.isNewExpression(node) ? ts.SignatureKind.Construct : ts.SignatureKind.Call;
            for (const signature of checker.getSignaturesOfType(checker.getTypeOfSymbolAtLocation(property, callable), kind)) {
              if (signature.declaration) candidates.add(signature.declaration);
            }
          }
        }
      } else {
        dispatch.candidatesOmitted = 'union-product-exceeds-16';
      }
    }
    return { dispatch, candidates: [...candidates], target: declaration };
  }
  function argumentFlows(node, signature, declaration) {
    if (!declaration) return;
    const parameters = signature.getParameters();
    for (const [index, argument] of (node.arguments ?? []).entries()) {
      if (ts.isSpreadElement(argument)) break;
      const parameter = parameters[index]?.valueDeclaration;
      if (parameter && !parameter.dotDotDotToken) {
        const origin = symbol(argument)?.valueDeclaration;
        edge('argument-flow', argument, [parameter], argument.getText(source), 'compiler', {
          ...(origin && { binding: locate(origin) }),
        });
      }
    }
  }
  function dataFlow(node) {
    if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.initializer) {
      const type = checker.getTypeAtLocation(node.name);
      edge('initializer-flow', node.initializer, [node.name], node.name.text, 'compiler', { bindingType: typeText(type) });
      const declarations = type.aliasSymbol?.declarations ?? type.getSymbol()?.declarations;
      if (declarations?.some(declaration => ts.isClassDeclaration(declaration) || ts.isInterfaceDeclaration(declaration)
        || ts.isTypeAliasDeclaration(declaration) || ts.isEnumDeclaration(declaration))) {
        edge('binding-type', node.name, declarations, typeText(type));
      }
    }
    if (ts.isBinaryExpression(node) && ts.isIdentifier(node.left)
      && node.operatorToken.kind === ts.SyntaxKind.EqualsToken) {
      const binding = symbol(node.left)?.valueDeclaration;
      if (binding) edge('assignment-flow', node.right, [binding], node.left.text);
    }
    if (ts.isReturnStatement(node) && node.expression) {
      for (let parent = node.parent; parent; parent = parent.parent) {
        if (!ts.isFunctionLike(parent)) continue;
        edge('return-flow', node.expression, [parent.name ?? parent], node.expression.getText(source));
        break;
      }
    }
    if (ts.isArrowFunction(node) && !ts.isBlock(node.body)) {
      const binding = ts.isVariableDeclaration(node.parent) ? node.parent.name : node;
      edge('return-flow', node.body, [binding], node.body.getText(source));
    }
  }
  function databaseEdges(node, declaration) {
    const { expression: call } = node;
    if (!ts.isPropertyAccessExpression(call.expression)) return;
    const delegate = call.expression.name.text;
    const scope = relative(path.dirname(project.config));
    const candidates = workspace.assets.models.filter(({ name, location }) => {
      return name[0].toLowerCase() + name.slice(1) === delegate && (!scope || location.file.startsWith(scope + '/'));
    });
    if (candidates.length !== 1) return;
    const model = candidates[0];
    edge('prisma-model', node, [model.location], model.name, 'heuristic', { declaration: locate(declaration) });
    const schemaDir = path.posix.dirname(model.location.file);
    for (const table of workspace.assets.tables) {
      if (table.name === model.table && (table.schema ?? 'public') === (model.schema ?? 'public')
        && table.location.file.startsWith(schemaDir + '/migrations/')) {
        edge('postgres-table', node, [table.location], table.name, 'heuristic', { model: model.location });
      }
    }
  }
  function zustandFactory(expression) {
    while (ts.isCallExpression(expression)) expression = expression.expression;
    const binding = importedCall(expression);
    return /^(create|createStore|createWithEqualityFn)$/.test(binding?.name ?? '')
      && /^zustand(?:\/|$)/.test(binding.module);
  }
  function isArrayIteration(node) {
    let owner = node.parent;
    while (owner && !ts.isFunctionLike(owner)) owner = owner.parent;
    const call = owner?.parent;
    if (!call || !ts.isCallExpression(call) || call.arguments[0] !== owner
      || !ts.isPropertyAccessExpression(call.expression)
      || !/^(map|flatMap|forEach|reduce|filter|some|every|find)$/.test(call.expression.name.text)) return false;
    const signature = checker.getResolvedSignature(call)?.getDeclaration();
    return signature && project.program.isSourceFileDefaultLibrary(signature.getSourceFile());
  }
  function directAwait(statement) {
    if (ts.isExpressionStatement(statement)) return ts.isAwaitExpression(statement.expression);
    if (!ts.isVariableStatement(statement) || statement.declarationList.declarations.length !== 1) return false;
    const value = statement.declarationList.declarations[0].initializer;
    return value && ts.isAwaitExpression(value);
  }
  function loopFor(node) {
    for (let parent = node.parent; parent && !ts.isFunctionLike(parent); parent = parent.parent) {
      if (ts.isIterationStatement(parent, false)) return parent;
    }
  }
  function cleanupCallback(callback) {
    if (!callback || !ts.isArrowFunction(callback) && !ts.isFunctionExpression(callback)) return;
    if (!ts.isBlock(callback.body)) {
      const value = ts.skipParentheses(callback.body);
      if (ts.isFunctionExpression(value) || ts.isArrowFunction(value)) return value;
    } else {
      for (const statement of callback.body.statements) {
        if (ts.isReturnStatement(statement) && statement.expression) {
          const value = ts.skipParentheses(statement.expression);
          if (ts.isFunctionExpression(value) || ts.isArrowFunction(value)) return value;
        }
      }
    }
  }
  function conditionalAncestor(node) {
    for (let child = node; child.parent && !ts.isFunctionLike(child.parent); child = child.parent) {
      const parent = child.parent;
      const conditionalBranch = (ts.isIfStatement(parent) && child !== parent.expression)
        || (ts.isConditionalExpression(parent) && child !== parent.condition);
      if (conditionalBranch || ts.isIterationStatement(parent, false)
        || (ts.isBinaryExpression(parent) && child === parent.right
          && [ts.SyntaxKind.AmpersandAmpersandToken, ts.SyntaxKind.BarBarToken, ts.SyntaxKind.QuestionQuestionToken].includes(parent.operatorToken.kind))) return parent;
    }
  }
  const fileDirectives = directives(ts, source);
  if (frameworks && route) feature('next-' + route.kind, source, route.route);
  if (frameworks) {
    for (const value of fileDirectives.filter(value => ['use client', 'use server', 'use cache'].includes(value))) {
      feature('directive', source, value);
    }
  }

  walk(ts, source, node => {
    if (relations) {
      dataFlow(node);
      if ((ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) && node.moduleSpecifier) {
        edge(ts.isImportDeclaration(node) ? 'import' : 'reexport', node.moduleSpecifier,
          symbol(node.moduleSpecifier)?.declarations, node.moduleSpecifier.text);
      }
      if (ts.isImportDeclaration(node) && node.importClause && !node.importClause.isTypeOnly) {
        for (const imported of symbol(node.moduleSpecifier)?.declarations ?? []) {
          if (!ts.isSourceFile(imported) || !project.inside(imported.fileName)) continue;
          const target = directives(ts, imported);
          if (!fileDirectives.includes('use client') && target.includes('use client')) edge('next-client-boundary', node, [imported], 'use client', 'heuristic');
          if (target.includes('use server')) edge('next-server-boundary', node, [imported], 'use server', 'heuristic');
        }
      }
      if (ts.isImportSpecifier(node) || ts.isExportSpecifier(node)) {
        const resolved = ts.isExportSpecifier(node)
          ? checker.getExportSpecifierLocalTargetSymbol(node) : symbol(node.name);
        const target = resolved && (resolved.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(resolved) : resolved);
        edge(ts.isImportSpecifier(node) ? 'import-symbol' : 'export-symbol', node, target?.declarations, node.name.text);
      }
      if (ts.isTypeReferenceNode(node)) {
        edge('type', node, symbol(node.typeName)?.declarations, node.typeName.getText(source));
      }
      if (ts.isExpressionWithTypeArguments(node) && ts.isHeritageClause(node.parent)) {
        edge(node.parent.token === ts.SyntaxKind.ImplementsKeyword ? 'implements' : 'extends',
          node, symbol(node.expression)?.declarations, node.expression.getText(source));
        const owner = node.parent.parent;
        const base = checker.getTypeAtLocation(node);
        if (ts.isClassDeclaration(owner) && checker.isTypeAssignableTo(checker.getTypeAtLocation(owner), base)) {
          const kind = node.parent.token === ts.SyntaxKind.ImplementsKeyword ? 'implements-member' : 'overrides-member';
          for (const method of owner.members) {
            if (!ts.isMethodDeclaration(method) || !method.body || !ts.isIdentifier(method.name)
                || ts.getCombinedModifierFlags(method) & (ts.ModifierFlags.Static | ts.ModifierFlags.Private)) continue;
            const inherited = checker.getPropertyOfType(base, method.name.text);
            const declarations = inherited?.declarations?.filter(d => ts.isMethodDeclaration(d) || ts.isMethodSignature(d));
            if (declarations?.length) edge(kind, method.name, declarations, method.name.text);
          }
        }
      }
      if (ts.isParameter(node) && node.type && ts.isConstructorDeclaration(node.parent)) {
        edge('constructor-dependency', node, checker.getTypeAtLocation(node.type).getSymbol()?.declarations,
          node.name.getText(source), 'heuristic');
      }
      if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
        const target = symbol(node.tagName);
        if (target) edge('jsx', node.tagName, target.declarations, node.tagName.getText(source));
      }
    }
    if (frameworks && route && ts.isVariableStatement(node) && node.parent === source
      && node.modifiers?.some(modifier => modifier.kind === ts.SyntaxKind.ExportKeyword)) {
      for (const declaration of node.declarationList.declarations) {
        const name = declaration.name.getText(source);
        if (['dynamic', 'revalidate', 'fetchCache', 'runtime', 'dynamicParams'].includes(name)) {
          feature('next-route-config', declaration, declaration.getText(source));
        }
      }
    }
    if (frameworks && route?.kind === 'route' && ts.isFunctionDeclaration(node) && node.parent === source
      && node.modifiers?.some(modifier => modifier.kind === ts.SyntaxKind.ExportKeyword)
      && /^(GET|HEAD|POST|PUT|DELETE|PATCH|OPTIONS)$/.test(node.name?.text ?? '')) {
      feature('next-route-handler', node, node.name.text);
    }
    if (performance && ts.isBlock(node)) {
      for (let index = 1; index < node.statements.length; index++) {
        if (directAwait(node.statements[index - 1]) && directAwait(node.statements[index])) {
          finding('sequential-await', node.statements[index], 'Consecutive statements await work sequentially. Check data and side-effect dependencies before running them concurrently.');
        }
      }
    }
    if (ts.isFunctionLike(node) && frameworks) {
      for (const value of directives(ts, node.body).filter(value => ['use server', 'use cache'].includes(value))) {
        feature('directive', node, value);
      }
    }
    if (ts.isCallExpression(node) || ts.isNewExpression(node)) {
      const expr = node.expression;
      const signature = checker.getResolvedSignature(node);
      const declaration = signature?.getDeclaration();
      if (relations) {
        const kind = ts.isNewExpression(node) ? 'construct' : 'call';
        const { dispatch, candidates, target } = describeCall(node, declaration);
        const detail = expr.getText(source);
        edge(kind, node, target ? [target] : [], detail, 'compiler', {
          awaited: ts.isAwaitExpression(node.parent),
          typeArguments: node.typeArguments?.map(argument => checker.typeToString(checker.getTypeAtLocation(argument))),
          dispatch,
        });
        if (candidates.length) edge('dispatch-candidate', node, candidates, detail, 'compiler', { dispatch });
        argumentFlows(node, signature, target);
        if (expr.kind === ts.SyntaxKind.ImportKeyword && node.arguments?.length) {
          edge('dynamic-import', node, symbol(node.arguments[0])?.declarations, node.arguments[0].getText(source));
        }
      }
      let binding = importedCall(expr);
      const method = ts.isPropertyAccessExpression(expr) ? expr.name.text : undefined;
      const module = moduleOf(declaration);
      if (['react', '@types/react'].includes(module) && declaration.name && ts.isIdentifier(declaration.name)) {
        binding = { module: 'react', name: declaration.name.text };
      }
      if (performance && binding?.module === 'react' && ts.isCallExpression(node)
        && /^use(Memo|Callback|Effect|LayoutEffect|InsertionEffect)$/.test(binding.name)) {
        const dependencies = node.arguments[1];
        if (dependencies && ts.isArrayLiteralExpression(dependencies)) {
          for (const element of dependencies.elements.map(element => ts.skipParentheses(element))) {
            if (ts.isObjectLiteralExpression(element) || ts.isArrayLiteralExpression(element)
              || ts.isArrowFunction(element) || ts.isFunctionExpression(element)) {
              finding('react-unstable-dependency', element, 'A dependency value is recreated whenever this hook runs. Check whether it defeats memoization or reruns an effect.');
            }
          }
        }
      }
      if (frameworks && module === 'zod' && method) feature('zod-call', node, method);
      if (frameworks && /^(parse|safeParse|parseAsync|safeParseAsync)$/.test(method ?? '')
        && (module === 'zod' || /^zod(?:\/|$)/.test(importedOrigin(expr)?.module ?? ''))) {
        feature('zod-validation', node, method, module === 'zod' ? 'compiler' : 'heuristic');
      }
      const receiver = method ? expr.expression : expr;
      const store = symbol(receiver)?.valueDeclaration;
      if ((relations || frameworks) && store && ts.isVariableDeclaration(store)
        && store.initializer && (store.parent.flags & ts.NodeFlags.Const)
        && ((store.getSourceFile() === source && zustandFactory(store.initializer)) || module === 'zustand')) {
        if (frameworks) feature('zustand-store-call', node, receiver.getText(source));
        if (relations) edge('zustand-store', node, [store], receiver.getText(source));
      }
      const fetchBinding = ts.isIdentifier(expr) && expr.text === 'fetch' && symbol(expr)?.valueDeclaration;
      if (ts.isCallExpression(node) && fetchBinding
        && project.program.isSourceFileDefaultLibrary(fetchBinding.getSourceFile())) {
        const url = node.arguments[0];
        if ((relations || frameworks) && url && ts.isStringLiteralLike(url) && /^\/(?!\/)/.test(url.text)) {
          const pathname = url.text.split(/[?#]/, 1)[0];
          const method = fetchMethod(ts, node);
          const target = method && routeTarget(workspace, pathname, method);
          if (target) {
            if (frameworks) feature('next-route-fetch', node, pathname, 'heuristic');
            if (relations) edge('next-route-fetch', node, [target], pathname, 'heuristic', { httpMethod: method });
          }
        }
        if (performance && (loopFor(node) || isArrayIteration(node))) {
          finding('fetch-in-loop', node, 'A fetch call may issue one network request per iteration. Check batching and concurrency.');
        }
      }
      if (frameworks && binding) {
        const { module, name } = binding;
        if ((module === 'react' && (/^use[A-Z]/.test(name) || name === 'createContext'))
          || /^(next\/(cache|headers|navigation)|zustand(?:\/.*)?|zod(?:\/.*)?)$/.test(module)) {
          feature('framework-call', node, module + ':' + name);
        }
        if (module === 'react' && /^use(?:Layout|Insertion)?Effect$/.test(name)) {
          const cleanup = cleanupCallback(node.arguments?.[0]);
          if (cleanup) feature('react-effect-cleanup', cleanup, name);
        }
        if (module === 'react' && /^use[A-Z]/.test(name) && conditionalAncestor(node)) {
          finding('conditional-react-hook', node, 'A React Hook is under conditional or loop control flow.');
        }
      }
      if (ts.isPropertyAccessExpression(expr)) {
        const method = expr.name.text;
        const prisma = /(?:^|\/)\@prisma\/client\/|(?:^|\/)\.prisma\/client\//.test(
          declaration?.getSourceFile().fileName.replaceAll('\\', '/') ?? '');
        if (frameworks && prisma) feature('prisma-call', node, expr.getText(source));
        if (relations && prisma) databaseEdges(node, declaration);
        if (performance && prisma && (loopFor(node) || isArrayIteration(node))) {
          finding('prisma-query-in-loop', node, 'Prisma call inside a loop may issue one query per iteration. Check batching and query counts.');
        }
        const args = node.arguments;
        const options = args?.[0];
        if (performance && prisma && method === 'findMany' && (!options || (ts.isObjectLiteralExpression(options)
          && !options.properties.some(prop => ts.isSpreadAssignment(prop) || prop.name?.getText(source).replace(/['"]/g, '') === 'take')))) {
          finding('prisma-unbounded-find-many', node, 'Prisma findMany has no explicit take. Result size depends on data and filters.');
        }
      }
    }
    if (frameworks && ts.isJsxAttribute(node) && node.name.getText(source) === 'className'
      && node.initializer && (ts.isStringLiteral(node.initializer)
        || ts.isJsxExpression(node.initializer) && node.initializer.expression
          && ts.isStringLiteralLike(node.initializer.expression))
      && hasDependency(workspace, source.fileName, 'tailwindcss')) {
      const literal = ts.isStringLiteral(node.initializer) ? node.initializer : node.initializer.expression;
      feature('tailwind-class-attribute', node, literal.text, 'heuristic');
    }
    if (performance && ts.isAwaitExpression(node) && loopFor(node)) {
      finding('await-in-loop', node, 'This await is inside a loop. Check iteration dependencies and repeated I/O.');
    }
    if (performance && fileDirectives.includes('use client') && ts.isJsxOpeningLikeElement(node)
      && node.tagName.getText(source) === 'img') {
      finding('client-img', node, 'Check image dimensions, loading priority and optimization for this client-side img.');
    }
  });
  return { edges, findings, features };
}

function routeInfo(file, projectDir) {
  if (projectDir && file.startsWith(projectDir + '/')) {
    const scoped = routeInfo(file.slice(projectDir.length + 1));
    if (scoped) return scoped;
  }
  const match = /^(?:src\/)?app\/(.*?)(page|route|layout)\.[jt]sx?$/.exec(file);
  if (!match || (match[1] && !match[1].endsWith('/'))) return;
  const parts = match[1].split('/').filter(Boolean);
  if (parts.some(part => part.startsWith('_') || /^\(\.{1,3}\)/.test(part))) return;
  return { route: '/' + parts.filter(part => !part.startsWith('@') && !/^\(.+\)$/.test(part)).join('/'), kind: match[2] };
}

function summarize(workspace, names, operation) {
  const assets = operation === 'performance' ? null : workspace.assets ??= indexAssets(workspace);
  const result = { edges: [], findings: [], features: [] };
  for (const name of names) {
    const entries = workspace.sources.get(name) ?? [];
    for (const { project, source, route } of entries) {
      const analysis = analyze(project, source, ['graph', 'trace'].includes(operation),
        ['framework', 'trace'].includes(operation), ['performance', 'trace'].includes(operation),
        workspace, route);
      for (const key of Object.keys(result)) {
        result[key].push(...analysis[key].map(item => entries.length > 1
          ? { ...item, project: project.relative(project.config) } : item));
      }
    }
    result.edges.push(...(assets?.edges.get(name) ?? []));
    result.features.push(...(assets?.features.get(name) ?? []));
  }
  for (const key of Object.keys(result)) {
    result[key] = [...new Map(result[key].map(item => [JSON.stringify(item), item])).values()];
  }
  return result;
}

function trace(workspace, route) {
  const entrypoints = [];
  const layouts = [];
  for (const [name, entries] of workspace.sources) {
    if (entries.some(entry => entry.route?.route === route && entry.route.kind !== 'layout')) entrypoints.push(name);
    if (entries.some(entry => entry.route?.kind === 'layout')) layouts.push(name);
  }
  if (!entrypoints.length) fail(`No App Router page or handler for ${route} (use the route pattern for dynamic segments)`);
  const pending = [...layouts.filter(name => entrypoints.some(entry => entry.startsWith(name.slice(0, name.lastIndexOf('/') + 1)))), ...entrypoints];
  const visited = new Set();
  const result = { entrypoints, edges: [], findings: [], features: [] };
  while (pending.length) {
    const name = pending.pop();
    if (visited.has(name)) continue;
    visited.add(name);
    const analysis = summarize(workspace, [name], 'trace');
    for (const key of ['edges', 'findings', 'features']) result[key].push(...analysis[key]);
    for (const { target } of analysis.edges) {
      if (target && (workspace.sources.has(target.file) || workspace.assets.files.has(target.file))
        && !visited.has(target.file)) pending.push(target.file);
    }
  }
  return result;
}

function sourcePosition(file, row, col, endpoint = false) {
  const line = Number(row) - 1;
  const column = Number(col) - 1;
  const starts = file.getLineStarts();
  const position = starts[line] + column;
  const end = (starts[line + 1] ?? file.text.length) - (starts[line + 1] ? 1 : 0);
  if (!Number.isInteger(line) || !Number.isInteger(column) || column < 0
    || !Number.isFinite(position) || (endpoint ? position > end : position >= end)
    || (!endpoint && /[\r\n]/.test(file.text[position]))) fail('Invalid source position.');
  return position;
}

function symbolAt(project, args) {
  if (args.length !== 3) fail(usage);
  const [name, row, col] = args;
  const source = project.file(name);
  const position = sourcePosition(source, row, col);
  function location(item) {
    const file = project.program.getSourceFile(item.fileName);
    const pos = file?.getLineAndCharacterOfPosition(item.textSpan.start);
    return {
      file: project.relative(item.fileName),
      line: pos && pos.line + 1,
      column: pos && pos.character + 1,
      start: item.textSpan.start,
      length: item.textSpan.length,
      confidence: 'compiler',
    };
  }
  const { service } = project;
  return {
    definitions: (service.getDefinitionAtPosition(source.fileName, position) ?? []).map(location),
    references: (service.getReferencesAtPosition(source.fileName, position) ?? []).map(location),
    implementations: (service.getImplementationAtPosition(source.fileName, position) ?? []).map(location),
  };
}

function identifier(ts, name) {
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, false, ts.LanguageVariant.Standard, name);
  return scanner.scan() === ts.SyntaxKind.Identifier && scanner.getTokenText() === name;
}

function preview(project, operation, args) {
  const { ts, service, checker, root, relative, config } = project;
  const file = project.file(args[0]);
  const changes = new Map();
  function add(name, span, text) {
    const source = project.file(name);
    const list = changes.get(source) ?? [];
    list.push({ start: span.start, length: span.length, text });
    changes.set(source, list);
  }
  const format = {
    indentSize: 2, tabSize: 2, convertTabsToSpaces: true,
    newLineCharacter: file.text.includes('\r\n') ? '\r\n' : '\n',
    insertSpaceAfterCommaDelimiter: true,
    insertSpaceBeforeAndAfterBinaryOperators: true,
    insertSpaceAfterSemicolonInForStatements: true,
    insertSpaceAfterKeywordsInControlFlowStatements: true,
    insertSpaceBeforeAndAfterFunctionBodyBraces: true,
    insertSpaceAfterOpeningAndBeforeClosingNonemptyBraces: true,
  };
  function addCompilerEdits(edits) {
    for (const edit of edits) {
      if (edit.isNewFile) fail('Compiler proposed a new file.');
      for (const change of edit.textChanges) add(edit.fileName, change.span, change.newText);
    }
  }
  let destination;
  if (operation === 'move-file') {
    if (args.length !== 2) fail(usage);
    destination = args[1];
    const target = editablePath(root, destination, true);
    if (path.extname(target) !== path.extname(file.fileName)) fail('File extension must stay the same.');
    changes.set(file, []);
    addCompilerEdits(service.getEditsForFileRename(file.fileName, target, format, {}));
  } else if (operation === 'format') {
    if (args.length !== 1) fail(usage);
    for (const change of service.getFormattingEditsForDocument(file.fileName, format)) {
      add(file.fileName, change.span, change.newText);
    }
  } else if (['replace-expression', 'replace-expressions', 'extract-function', 'extract-component', 'move-declaration'].includes(operation)) {
    const replace = operation.startsWith('replace-expression');
    const moveDeclaration = operation === 'move-declaration';
    if (args.length !== (replace || moveDeclaration ? 6 : 5)) fail(usage);
    const pos = sourcePosition(file, args[1], args[2]);
    const end = sourcePosition(file, args[3], args[4], true);
    if (pos >= end) fail('Expected a nonempty selection.');
    if (replace) {
      let expression;
      walk(ts, file, node => {
        if (ts.isExpressionNode(node) && node.getStart(file) === pos && node.end === end) expression = node;
      });
      if (!expression) fail('Select one complete expression.');
      const parsed = ts.createSourceFile('replacement.tsx', '(' + args[5] + ');', ts.ScriptTarget.Latest, true);
      const statement = parsed.statements[0];
      if (parsed.parseDiagnostics.length || parsed.statements.length !== 1
        || !ts.isExpressionStatement(statement) || !ts.isParenthesizedExpression(statement.expression)) {
        fail('Expected one replacement expression.');
      }
      const replacement = '(' + args[5] + ')';
      if (operation === 'replace-expression') {
        add(file.fileName, { start: pos, length: end - pos }, replacement);
      } else {
        const sample = expression.getText(file);
        walk(ts, file, node => {
          if (node.kind === expression.kind && ts.isExpressionNode(node) && node.getText(file) === sample) {
            add(file.fileName, { start: node.getStart(file), length: node.getWidth(file) }, replacement);
          }
        });
      }
    } else if (moveDeclaration) {
      const target = project.file(args[5]);
      if (target === file || !ts.isExternalModule(file) || !ts.isExternalModule(target)
        || !isDeepStrictEqual(directives(ts, file), directives(ts, target))) {
        fail('Choose a different module with matching file directives.');
      }
      const statement = file.statements.find(node => node.getStart(file) === pos && node.end === end);
      if (!statement || !(ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)
        || ts.isVariableStatement(statement))) {
        fail('Select one complete top-level function, class or variable statement.');
      }
      const range = { pos, end };
      const preferences = { allowTextChangesInNewFiles: true };
      const refactors = service.getApplicableRefactors(file.fileName, range, preferences, 'invoked', 'refactor.move.file', true);
      const refactor = refactors.find(item => item.name === 'Move to file');
      const action = refactor?.actions.find(item => !item.notApplicableReason);
      if (!action) fail('TypeScript cannot move this declaration.');
      const info = service.getEditsForRefactor(file.fileName, format, range, refactor.name, action.name,
        preferences, { targetFile: target.fileName });
      if (!info?.edits.length) fail(info?.notApplicableReason ?? 'TypeScript returned no declaration move edits.');
      addCompilerEdits(info.edits);
    } else if (operation === 'extract-component') {
      let jsx;
      walk(ts, file, node => {
        if ((ts.isJsxElement(node) || ts.isJsxFragment(node) || ts.isJsxSelfClosingElement(node))
          && node.getStart(file) === pos && node.end === end) jsx = node;
        if (ts.isIdentifier(node) && node.text === 'ExtractedComponent') fail('ExtractedComponent already occurs in the file.');
      });
      if (!jsx) fail('Select one complete JSX element or fragment.');
      walk(ts, jsx, node => {
        if (ts.isJsxExpression(node) || ts.isJsxSpreadAttribute(node)
          || (ts.isJsxOpeningLikeElement(node) && !/^[a-z][a-zA-Z0-9-]*$/.test(node.tagName.getText(file)))
          || (ts.isJsxAttribute(node) && ['ref', 'key'].includes(node.name.getText(file)))) {
          fail('Component extraction supports static intrinsic JSX without expressions, spreads, refs or keys.');
        }
      });
      add(file.fileName, { start: pos, length: end - pos }, '<ExtractedComponent />');
      add(file.fileName, { start: file.text.length, length: 0 },
        format.newLineCharacter + 'function ExtractedComponent() { return (' + jsx.getText(file) + '); }'
        + format.newLineCharacter);
    } else {
      const kind = 'refactor.extract.function';
      const range = { pos, end };
      const refactors = service.getApplicableRefactors(file.fileName, range, {}, 'invoked', kind);
      const choice = refactors.map(refactor => ({
        refactor, action: refactor.actions.find(action => !action.notApplicableReason && !action.isInteractive),
      })).find(item => item.action);
      if (!choice) fail('TypeScript cannot extract this selection.');
      const info = service.getEditsForRefactor(file.fileName, format, range, choice.refactor.name, choice.action.name, {});
      if (!info?.edits.length) fail('TypeScript returned no extraction edits.');
      addCompilerEdits(info.edits);
    }
  } else if (operation === 'add-parameter') {
    const [, row, col, name, literal] = args;
    if (args.length !== 5 || !identifier(ts, name)) fail(usage);
    const parsed = ts.createSourceFile('default.ts', literal, ts.ScriptTarget.Latest, true);
    const statement = parsed.statements[0];
    const value = statement && ts.isExpressionStatement(statement) && statement.expression;
    if (!value || value.getStart(parsed) !== 0 || value.end !== literal.length || parsed.parseDiagnostics.length
      || !(ts.isStringLiteral(value) || ts.isNumericLiteral(value)
        || [ts.SyntaxKind.TrueKeyword, ts.SyntaxKind.FalseKeyword, ts.SyntaxKind.NullKeyword].includes(value.kind))) {
      fail('Use a string, number, boolean or null literal.');
    }
    const position = sourcePosition(file, row, col);
    let declaration;
    walk(ts, file, node => {
      if (ts.isFunctionDeclaration(node) && node.name && node.name.getStart(file) <= position
        && position < node.name.end) declaration = node;
    });
    if (!declaration?.body || declaration.parameters.some(parameter => parameter.dotDotDotToken)
      || checker.getSymbolAtLocation(declaration.name)?.declarations.length !== 1) {
      fail('Choose a named function declaration with one implementation and no rest parameter.');
    }
    walk(ts, declaration, node => {
      if (ts.isIdentifier(node) && [name, 'arguments'].includes(node.text)) {
        fail('Parameter could capture a name or change arguments.');
      }
    });
    function append(source, list, text) {
      const separator = list.length && !list.hasTrailingComma ? ', ' : list.length ? ' ' : '';
      add(source.fileName, { start: list.end, length: 0 }, separator + text);
    }
    append(file, declaration.parameters, name + ' = ' + literal);
    for (const source of project.files) walk(ts, source, node => {
      if (!ts.isCallExpression(node) || checker.getResolvedSignature(node)?.declaration !== declaration) return;
      if (node.arguments.some(ts.isSpreadElement) || node.arguments.length > declaration.parameters.length) {
        fail('Cannot update a call with spread or extra arguments.');
      }
      const padding = Array(declaration.parameters.length - node.arguments.length).fill('void 0');
      append(source, node.arguments, [...padding, literal].join(', '));
    });
  } else if (operation === 'rename') {
    const [, row, col, name] = args;
    if (args.length !== 4 || !identifier(ts, name)) fail('Expected FILE LINE COLUMN and a TypeScript identifier.');
    const position = sourcePosition(file, row, col);
    const info = service.getRenameInfo(file.fileName, position, { allowRenameOfImportPath: false });
    if (!info.canRename) fail(info.localizedErrorMessage);
    if (name === info.displayName) fail('New name matches the current name.');
    for (const edit of service.findRenameLocations(file.fileName, position, false, false, true) ?? []) {
      add(edit.fileName, edit.textSpan, (edit.prefixText ?? '') + name + (edit.suffixText ?? ''));
    }
    for (const source of changes.keys()) {
      // Reject possible capture even when assigning the new binding would still type-check.
      walk(ts, source, node => {
        if (ts.isIdentifier(node) && node.text === name) fail(`New name already occurs in ${relative(source.fileName)}.`);
      });
      if (checker.resolveName(name, source, ts.SymbolFlags.Value | ts.SymbolFlags.Type | ts.SymbolFlags.Namespace, false)) {
        fail(`New name already occurs in scope for ${relative(source.fileName)}.`);
      }
    }
  } else if (operation === 'add-field') {
    const [, type, name, value] = args;
    if (args.length !== 4 || !identifier(ts, name)) fail('Expected FILE INTERFACE FIELD TYPE.');
    const nodes = file.statements.filter(node => ts.isInterfaceDeclaration(node) && node.name.text === type);
    if (nodes.length !== 1) fail('Expected one top-level interface declaration in the file.');
    const [node] = nodes;
    if (checker.getSymbolAtLocation(node.name)?.declarations?.length !== 1
      || checker.getTypeAtLocation(node).getProperty(name)) fail('Field already exists or interface is merged.');
    const snippet = ts.createSourceFile('field.ts', `interface Field { ${name}?: ${value}; }`, ts.ScriptTarget.Latest, true);
    if (snippet.parseDiagnostics.length || snippet.statements.length !== 1
      || snippet.statements[0].members.length !== 1
      || snippet.statements[0].members[0].name?.getText(snippet) !== name) fail('Expected a single valid field type.');
    const close = node.getLastToken(file).getStart(file);
    const last = node.members.at(-1);
    const newline = file.text.includes('\r\n') ? '\r\n' : '\n';
    const closingIndent = file.text.slice(file.text.lastIndexOf('\n', close - 1) + 1, close);
    const field = `${name}?: ${value};`;
    const needsSeparator = last && !/[;,]/.test(file.text[last.end - 1]);
    if (/^[ \t]*$/.test(closingIndent)) {
      if (needsSeparator) add(file.fileName, { start: last.end, length: 0 }, ';');
      const first = node.members[0]?.getStart(file);
      const indentation = first === undefined ? '' : file.text.slice(file.text.lastIndexOf('\n', first - 1) + 1, first);
      const indent = /^[ \t]+$/.test(indentation) ? indentation : closingIndent + '  ';
      add(file.fileName, { start: close - closingIndent.length, length: 0 }, indent + field + newline);
    } else {
      if (needsSeparator && last.end !== close) add(file.fileName, { start: last.end, length: 0 }, ';');
      const separator = needsSeparator && last.end === close ? ';' : '';
      add(file.fileName, { start: close, length: 0 }, separator + (/[ \t]/.test(file.text[close - 1]) ? '' : ' ') + field + ' ');
    }
  } else {
    if (args.length !== 1) fail('Expected a single FILE.');
    for (const edit of service.organizeImports({ type: 'file', fileName: file.fileName, mode: ts.OrganizeImportsMode.RemoveUnused }, {}, {})) {
      for (const change of edit.textChanges) add(edit.fileName, change.span, change.newText);
    }
  }
  const files = [];
  for (const [source, edits] of changes) {
    const name = relative(source.fileName);
    const physical = editablePath(root, name);
    const raw = fs.readFileSync(physical);
    const before = raw.toString('utf8');
    const bom = Number(before.startsWith('\uFEFF'));
    if (!Buffer.from(before).equals(raw) || before.slice(bom) !== source.text) fail(`Unsupported encoding or concurrent change: ${name}`);
    let after = before;
    let boundary = source.text.length;
    edits.sort((a, b) => b.start - a.start);
    for (const edit of edits) {
      if (edit.start < 0 || edit.length < 0 || edit.start + edit.length > boundary) fail(`Overlapping or invalid edits: ${name}`);
      boundary = edit.start;
      const start = edit.start + bom;
      edit.oldText = before.slice(start, start + edit.length);
      after = after.slice(0, start) + edit.text + after.slice(start + edit.length);
    }
    const move = destination && source === file ? { destination } : {};
    if (before !== after || move.destination) files.push({ file: name, ...move, sha256: digest(before), resultSha256: digest(after), edits, before, after });
  }
  files.sort((a, b) => a.file.localeCompare(b.file));
  return { version: 1, root, project: relative(config), operation, args, files };
}

function publicPlan(plan) {
  return { ...plan, files: plan.files.map(({ before, after, ...file }) => file) };
}

function checkTypes(project, plan) {
  const overlay = new Map(plan.files.map(file => [
    path.join(plan.root, file.file), file.after.replace(/^\uFEFF/, ''),
  ]));
  const moved = plan.files.find(file => file.destination);
  let move;
  if (moved) {
    move = [moved.file, moved.destination].map(name => path.join(plan.root, name));
    overlay.set(move[1], overlay.get(move[0]));
    overlay.set(move[0], undefined);
  }
  const updated = openProject(project.root, project.config, overlay, project.ts, move, project.program.getRootFileNames());
  if (move && !updated.program.getSourceFile(move[1])) fail('Moved file is outside the updated program.');
  function errors(program) {
    return project.ts.getPreEmitDiagnostics(program).filter(item => item.category === project.ts.DiagnosticCategory.Error);
  }
  function key(item) {
    return JSON.stringify([move && item.file?.fileName === move[1] ? move[0] : item.file?.fileName, item.code, project.ts.flattenDiagnosticMessageText(item.messageText, '\n')]);
  }
  const existing = new Map();
  for (const issue of errors(project.program)) existing.set(key(issue), (existing.get(key(issue)) ?? 0) + 1);
  for (const issue of errors(updated.program)) {
    const count = existing.get(key(issue)) ?? 0;
    if (!count) fail(`Edit introduces TS${issue.code}: ${project.ts.flattenDiagnosticMessageText(issue.messageText, '\n')}`);
    existing.set(key(issue), count - 1);
  }
}

function main(argv) {
  let root = process.cwd();
  const configs = [];
  while (['--root', '--project'].includes(argv[0])) {
    const option = argv.shift();
    const value = argv.shift();
    if (!value) fail(`Missing value for ${option}`);
    if (option === '--root') root = value;
    else configs.push(value);
  }
  const [operation, ...args] = argv;
  if (!operation || operation === '--help') return { usage };
  root = fs.realpathSync(root);
  if (operation === 'rollback') {
    if (args.length !== 1) fail(usage);
    return transact(root, null, args[0]);
  }
  let config = configs[0];
  let supplied;
  if (operation === 'apply') {
    if (args.length !== 1) fail(usage);
    supplied = JSON.parse(fs.readFileSync(path.resolve(root, args[0]), 'utf8'));
    if (supplied?.version !== 1 || supplied.root !== root || !editOps.includes(supplied.operation)
      || typeof supplied.project !== 'string' || !Array.isArray(supplied.args)
      || !supplied.args.every(arg => typeof arg === 'string')) fail('Invalid plan or wrong project root.');
    config ??= supplied.project;
  }
  if (![...editOps, 'apply', 'trace', 'graph', 'symbol', 'framework', 'performance'].includes(operation)) fail(usage);
  if (['graph', 'trace', 'framework', 'performance'].includes(operation)) {
    const defaultProjects = fs.existsSync(path.join(root, 'tsconfig.json'))
      || !['graph', 'framework'].includes(operation) ? ['tsconfig.json'] : [];
    const workspace = openWorkspace(root, configs.length ? configs : defaultProjects);
    const { projects, sources } = workspace;
    const relative = file => path.relative(root, file).split(path.sep).join('/');
    const result = {
      version: 1, project: projects.length ? relative(projects[0].config) : null,
      typescript: projects[0]?.ts.version ?? null, projects: projects.map(project => relative(project.config)),
    };
    if (operation === 'trace') {
      if (args.length !== 1 || !args[0].startsWith('/')) fail(usage);
      const analysis = trace(workspace, args[0]);
      return { ...result, ...analysis, coverage: workspace.assets.coverage };
    }
    if (args.length > 1) fail(usage);
    const requested = args.length ? relative(path.resolve(root, args[0])) : undefined;
    const assets = operation === 'performance' ? null : workspace.assets = indexAssets(workspace, requested);
    const available = new Set([...sources.keys(), ...(assets?.files ?? [])]);
    const files = requested === undefined ? [...available] : [requested];
    if (files.some(file => !available.has(file))) fail(`File is outside the configured analysis scope: ${args[0]}`);
    const { edges, findings, features } = summarize(workspace, files, operation);
    const scoped = { ...result, files, ...(assets && { coverage: assets.coverage }) };
    if (operation === 'graph') return { ...scoped, edges };
    if (operation === 'framework') return { ...scoped, features, findings };
    return { ...scoped, findings };
  }
  if (configs.length > 1) fail('Choose one --project for symbol queries and edits.');
  const project = openProject(root, path.resolve(root, config ?? 'tsconfig.json'));
  if (editOps.includes(operation)) return publicPlan(preview(project, operation, args));
  if (operation === 'apply') {
    const fresh = preview(project, supplied.operation, supplied.args);
    if (!isDeepStrictEqual(publicPlan(fresh), supplied)) fail('Plan differs from current sources. Regenerate the preview.');
    if (!fresh.files.length) fail('Plan has no changes.');
    checkTypes(project, fresh);
    return transact(root, fresh.files);
  }
  return { version: 1, project: project.relative(project.config), typescript: project.ts.version, ...symbolAt(project, args) };
}

try {
  console.log(JSON.stringify(main(process.argv.slice(2)), null, 2));
} catch (error) {
  console.error(`semantic: ${error.message}`);
  process.exitCode = 1;
}
