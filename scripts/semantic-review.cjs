const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

const flags = ['--root', '--project', '--base'];
const sourceFile = /\.[cm]?[jt]sx?$/i;
const testFile = /(?:^|\/)(?:__tests__|tests?)\/.*\.[cm]?[jt]sx?$|\.(?:test|spec)\.[cm]?[jt]sx?$/i;

function loadCompiler(root, config) {
  if (process.env.CGRX_TYPESCRIPT) return require(path.resolve(process.env.CGRX_TYPESCRIPT));
  return require(require.resolve('typescript', { paths: [path.dirname(config), root, __dirname] }));
}

function baselineSystem(ts, root, changed, tree, git, reasons) {
  const overlay = new Map();
  const directories = new Map();

  for (const file of changed) {
    const absolute = path.join(root, file);
    const entry = tree.get(file);
    if (entry && !entry.mode.startsWith('100')) reasons.add(`Unsupported Git entry at the base: ${file}`);
    overlay.set(absolute, entry?.mode.startsWith('100') ? git('cat-file', 'blob', entry.blob) : undefined);
    if (overlay.get(absolute) === undefined) continue;
    for (let child = absolute; child !== root; child = path.dirname(child)) {
      const parent = path.dirname(child);
      if (!directories.has(parent)) directories.set(parent, { files: [], directories: [] });
      directories.get(parent)[child === absolute ? 'files' : 'directories'].push(path.basename(child));
    }
  }

  const readFile = file => overlay.has(path.resolve(file)) ? overlay.get(path.resolve(file)) : ts.sys.readFile(file);
  const fileExists = file => overlay.has(path.resolve(file)) ? overlay.get(path.resolve(file)) !== undefined : ts.sys.fileExists(file);
  return {
    ...ts.sys,
    readFile,
    fileExists,
    directoryExists: dir => directories.has(path.resolve(dir)) || ts.sys.directoryExists(dir),
    realpath: file => overlay.has(path.resolve(file)) ? path.resolve(file) : ts.sys.realpath(file),
    readDirectory: (dir, extensions, excludes, includes, depth) => ts.matchFiles(
      dir, extensions, excludes, includes, ts.sys.useCaseSensitiveFileNames, root, depth,
      directory => {
        const disk = ts.sys.getAccessibleFileSystemEntries(directory);
        const base = directories.get(path.resolve(directory));
        return {
          files: [...new Set([...disk.files, ...(base?.files ?? [])])]
            .filter(name => fileExists(path.join(directory, name))),
          directories: [...new Set([...disk.directories, ...(base?.directories ?? [])])],
        };
      },
      ts.sys.realpath,
    ),
  };
}

function functionSignals(ts, program, source, printer, file) {
  const checker = program.getTypeChecker();
  const functions = new Map(), risks = [];
  const print = node => printer.printNode(ts.EmitHint.Unspecified, node, source);
  const local = node => {
    const { line, character } = source.getLineAndCharacterOfPosition(node.getStart(source));
    return { file, line: line + 1, column: character + 1 };
  };
  function walk(node, visit, descendFunctions = true) {
    visit(node);
    ts.forEachChild(node, child => {
      if (descendFunctions || !ts.isFunctionLike(child)) walk(child, visit, descendFunctions);
    });
  }
  function risk(rule, symbol, key, reason, nodes) {
    risks.push({ rule, file, symbol, key, reason, confidence: 'heuristic', verified: false, evidence: nodes.map(local) });
  }
  function runtimeCall(node, name) {
    if (!node || !ts.isCallExpression(node) || !ts.isIdentifier(node.expression) || node.expression.text !== name) return false;
    const declaration = checker.getSymbolAtLocation(node.expression)?.valueDeclaration;
    return declaration && (program.isSourceFileDefaultLibrary(declaration.getSourceFile())
      || /\/node_modules\/@types\/node\//.test(declaration.getSourceFile().fileName.replaceAll('\\', '/')));
  }
  function fileOpen(node) {
    if (!node || !ts.isAwaitExpression(node) || !ts.isCallExpression(node.expression)) return;
    const call = node.expression.expression;
    const imported = ts.isIdentifier(call) ? checker.getSymbolAtLocation(call)?.declarations?.[0]
      : ts.isPropertyAccessExpression(call) && checker.getSymbolAtLocation(call.expression)?.declarations?.[0];
    const declaration = imported && (ts.isImportSpecifier(imported) ? imported.parent.parent.parent
      : ts.isNamespaceImport(imported) ? imported.parent.parent : undefined);
    const name = ts.isIdentifier(call) && imported && ts.isImportSpecifier(imported) ? (imported.propertyName ?? imported.name).text
      : ts.isPropertyAccessExpression(call) && imported && ts.isNamespaceImport(imported) ? call.name.text : undefined;
    if (name === 'open' && declaration && ts.isImportDeclaration(declaration)
      && /^(?:node:)?fs\/promises$/.test(declaration.moduleSpecifier.text)) return node.expression;
  }
  function reviewHandle(owner, symbol, declaration, opened, kind) {
    const handle = checker.getSymbolAtLocation(declaration.name);
    if (!handle) return;
    const evidence = [opened];
    let escapesOrCloses = false;
    walk(owner.body, node => {
      if (!ts.isIdentifier(node) || node === declaration.name || checker.getSymbolAtLocation(node) !== handle) return;
      const access = node.parent;
      if (kind === 'file' && ts.isPropertyAccessExpression(access) && access.expression === node
        && ts.isCallExpression(access.parent) && access.parent.expression === access
        && /^(appendFile|chmod|chown|datasync|read|readFile|readv|stat|sync|truncate|utimes|write|writeFile|writev)$/.test(access.name.text)) {
        if (evidence.length === 1) evidence.push(access.parent);
      } else {
        escapesOrCloses = true;
      }
    });
    if (!escapesOrCloses) risk('resource-without-release', symbol, kind + ':' + handle.name,
      kind === 'file' ? 'The file handle is opened locally and has no close call or visible ownership transfer.'
        : 'The interval handle is never used for cleanup or passed to another owner within this function.', evidence);
  }
  function inspect(owner, symbol) {
    if (!ts.isBlock(owner.body)) return;
    const statements = owner.body.statements;
    const snapshots = new Map();
    const writes = new Set();
    let boundary;
    for (const statement of statements) {
      const varDecl = ts.isVariableStatement(statement) && statement.declarationList.declarations.length === 1
        ? statement.declarationList.declarations[0] : undefined;
      const expr = varDecl?.initializer ?? (ts.isExpressionStatement(statement) && statement.expression);
      if (!expr) continue;
      if (ts.isAwaitExpression(expr)) boundary = expr;
      if (varDecl && ts.isIdentifier(varDecl.name) && ts.isIdentifier(expr)
        && varDecl.parent.flags & ts.NodeFlags.Const) {
        const captured = checker.getSymbolAtLocation(expr);
        const binding = checker.getSymbolAtLocation(varDecl.name);
        const declaration = captured?.valueDeclaration;
        if (binding && declaration && ts.isVariableDeclaration(declaration)
          && declaration.getSourceFile() === source && declaration.end < owner.pos
          && declaration.parent.flags & ts.NodeFlags.Let) {
          snapshots.set(captured, { read: expr, binding, boundary });
        }
      }
      if (ts.isBinaryExpression(expr) && ts.isIdentifier(expr.left)
        && expr.operatorToken.kind === ts.SyntaxKind.EqualsToken) {
        const captured = checker.getSymbolAtLocation(expr.left);
        const read = snapshots.get(captured);
        if (read && boundary && boundary !== read.boundary && !writes.has(captured)) {
          let dependsOnSnapshot = false;
          walk(expr.right, node => {
            if (ts.isIdentifier(node) && checker.getSymbolAtLocation(node) === read.binding) dependsOnSnapshot = true;
          }, false);
          if (dependsOnSnapshot) {
            risk('shared-state-across-await', symbol, captured.name,
              'A captured mutable binding is read before an await and overwritten using that snapshot after suspension.',
              [read.read, boundary, expr.left]);
          }
        }
        writes.add(captured);
      }
      const opened = fileOpen(expr);
      if (varDecl && ts.isIdentifier(varDecl.name) && !(varDecl.parent.flags & ts.NodeFlags.Using)
        && (opened || runtimeCall(expr, 'setInterval'))) {
        reviewHandle(owner, symbol, varDecl, opened ?? expr, opened ? 'file' : 'interval');
      } else if (ts.isExpressionStatement(statement) && runtimeCall(expr, 'setInterval')) {
        risk('resource-without-release', symbol, 'setInterval:discarded',
          'The interval handle is discarded, so this call site cannot release it using the handle.', [expr]);
      }
    }
  }
  function visit(node, scope = []) {
    const name = node.name ?? (ts.isVariableDeclaration(node.parent) ? node.parent.name : undefined);
    const named = name && (ts.isIdentifier(name) || ts.isPrivateIdentifier(name) || ts.isStringLiteral(name));
    if (ts.isFunctionLike(node) && node.body && (named || ts.isConstructorDeclaration(node))) {
      scope = [...scope, named ? name.text : 'constructor'];
      const symbol = scope.join('.');
      const key = symbol + ':' + ts.SyntaxKind[node.kind] + (node.modifiers?.some(item => item.kind === ts.SyntaxKind.StaticKeyword) ? ':static' : '');
      const header = JSON.stringify([
        node.modifiers?.some(item => item.kind === ts.SyntaxKind.AsyncKeyword) ?? false,
        Boolean(node.asteriskToken),
        node.parameters.map(parameter => [print(parameter.name), Boolean(parameter.dotDotDotToken),
          parameter.initializer ? print(parameter.initializer) : null]),
      ]);
      const nodes = ts.isBlock(node.body) ? node.body.statements : [node.body];
      const body = nodes.map(statement => ({ text: print(statement), location: local(statement) }));
      functions.set(key, functions.has(key) ? null : { symbol, location: local(name ?? node), header, body, node });

    } else if ((ts.isClassDeclaration(node) || ts.isClassExpression(node)) && named) {
      scope = [...scope, name.text];
    }
    ts.forEachChild(node, child => visit(child, scope));
  }
  ts.forEachChild(source, node => visit(node));
  for (const [key, fn] of functions) {
    if (!fn) continue;
    inspect(fn.node, fn.symbol);
    delete fn.node;
  }
  return { functions, risks };
}

function introduced(left, right) {
  const counts = new Map();
  for (const item of right) counts.set(item.key, (counts.get(item.key) ?? 0) + 1);
  return left.filter(item => {
    const count = counts.get(item.key) ?? 0;
    if (count) counts.set(item.key, count - 1);
    return !count;
  });
}

function migrationRisks(file, sql) {
  if (!sql) return [];
  const risks = [];
  const token = /--[^\r\n]*|\/\*|(?<dollar>\$(?:[a-zA-Z_]\w*)?\$)[\s\S]*?\k<dollar>|[eE]'(?:''|\\[\s\S]|[^'\\])*'|'(?:''|[^'])*'|"(?:""|[^"])*"|[a-zA-Z_][\w$]*|[^\s]/g;
  const statements = [];
  let statement = [];
  for (let match; (match = token.exec(sql)); ) {
    const text = match[0];
    if (text.startsWith('--')) continue;
    if (text === '/*') {
      const comments = /\/\*|\*\//g;
      comments.lastIndex = token.lastIndex;
      let depth = 1;
      for (let next; depth && (next = comments.exec(sql)); ) depth += next[0] === '/*' ? 1 : -1;
      token.lastIndex = depth ? sql.length : comments.lastIndex;
      continue;
    }
    if (text === ';') {
      if (statement.length) statements.push(statement);
      statement = [];
    } else {
      statement.push({ text, value: /^[a-zA-Z_][\w$]*$/.test(text) ? text.toUpperCase() : text, index: match.index });
    }
  }
  if (statement.length) statements.push(statement);
  function add(rule, reason, tokens, anchor) {
    const prefix = sql.slice(0, anchor.index);
    risks.push({
      rule, reason, file, key: JSON.stringify([rule, ...tokens.map(item => item.value)]),
      confidence: 'heuristic', verified: false,
      evidence: [{ file, line: prefix.split('\n').length, column: prefix.length - prefix.lastIndexOf('\n') }],
    });
  }
  for (const tokens of statements) {
    const [first, second] = tokens;
    const prefix = `${first.value} ${second?.value}`;
    if (['DROP TABLE', 'DROP SCHEMA', 'DROP TYPE'].includes(prefix)) {
      add('sql-drop-' + second.value.toLowerCase(), 'The migration drops a database object. Check data retention and dependent objects.', tokens, first);
    } else if (first.value === 'TRUNCATE') {
      add('sql-truncate', 'The migration truncates a table. Check data retention and dependent objects.', tokens, first);
    } else if (prefix === 'CREATE INDEX' || prefix === 'CREATE UNIQUE' && tokens[2]?.value === 'INDEX') {
      const index = prefix === 'CREATE INDEX' ? 2 : 3;
      if (tokens[index]?.value !== 'CONCURRENTLY') {
        add('sql-index-build-lock', 'The PostgreSQL index build has no CONCURRENTLY clause and may block writes.', tokens, first);
      }
    } else if (prefix === 'ALTER TABLE') {
      let start = 2;
      if (tokens[start]?.value === 'IF' && tokens[start + 1]?.value === 'EXISTS') start += 2;
      if (tokens[start]?.value === 'ONLY') start++;
      const relation = start;
      start++;
      while (tokens[start]?.value === '.' && tokens[start + 1]) start += 2;
      if (tokens[start]?.value === '*') start++;
      const table = tokens.slice(relation, start);
      let depth = 0, action = start;
      for (let i = start; i <= tokens.length; i++) {
        const value = tokens[i]?.value;
        if (value === '(') depth++;
        if (value === ')') depth--;
        if (i !== tokens.length && (value !== ',' || depth !== 0)) continue;
        const clause = tokens.slice(action, i);
        const [verb, noun] = clause.map(item => item.value);
        const columnChange = clause.slice(noun === 'COLUMN' ? 3 : 2).map(item => item.value).join(' ');
        if (verb === 'DROP' && (noun === 'COLUMN' || !['CONSTRAINT', undefined].includes(noun))) {
          add('sql-drop-column', 'The migration removes a table column. Check data retention and application compatibility.', [...table, ...clause], clause[0]);
        } else if (verb === 'ALTER' && /^(?:(?:SET DATA )?TYPE|SET NOT NULL)(?: |$)/.test(columnChange)) {
          add('sql-column-revalidation', 'The column alteration can require validation or a table rewrite. Check table size and lock behavior.', [...table, ...clause], clause[0]);
        }
        action = i + 1;
      }
    }
  }
  return risks;
}

function snapshot(ts, system, root, config, reasons, side, changed) {
  const compareContracts = changed.size > 0;
  const signals = new Map();
  const printer = ts.createPrinter({ removeComments: true });
  const name = file => path.relative(root, file).split(path.sep).join('/');
  const local = file => !name(file).startsWith('../') && !name(file).split('/').includes('node_modules');
  const read = ts.readConfigFile(config, system.readFile);
  const parsed = read.error
    ? { options: {}, fileNames: [], errors: [read.error] }
    : ts.parseJsonConfigFileContent(read.config, system, path.dirname(config), {}, config);

  function program(options) {
    const host = ts.createCompilerHost(options);
    Object.assign(host, {
      fileExists: system.fileExists, readFile: system.readFile, directoryExists: system.directoryExists,
      readDirectory: system.readDirectory, realpath: system.realpath,
      getCurrentDirectory: () => root, writeFile: () => {},
      useSourceOfProjectReferenceRedirect: () => true,
    });
    return ts.createProgram({
      rootNames: parsed.fileNames, options, host, projectReferences: parsed.projectReferences,
    });
  }

  const analysis = program(parsed.options);
  const conditions = [...parsed.errors, ...ts.getPreEmitDiagnostics(analysis)];
  const diagnostics = conditions.map(diagnostic => ({
    file: diagnostic.file ? name(diagnostic.file.fileName) : null,
    line: diagnostic.file && diagnostic.start !== undefined
      ? diagnostic.file.getLineAndCharacterOfPosition(diagnostic.start).line + 1 : null,
    code: diagnostic.code,
    category: ts.DiagnosticCategory[diagnostic.category].toLowerCase(),
    message: ts.flattenDiagnosticMessageText(diagnostic.messageText, '\n'),
  }));
  for (const diagnostic of parsed.errors) {
    reasons.add(`${side} configuration TS${diagnostic.code}: ${ts.flattenDiagnosticMessageText(diagnostic.messageText, ' ')}`);
  }
  if (parsed.options.outFile) reasons.add(`${side}: bundled declarations require separate review`);

  const sources = analysis.getSourceFiles().filter(file => local(file.fileName));
  const graph = new Map(sources.map(file => [name(file.fileName), new Set()]));
  const ambient = new Set();
  const ambientModules = analysis.getTypeChecker().getAmbientModules();
  function moduleFiles(specifier) {
    return ambientModules.filter(symbol => {
      const pattern = symbol.name.slice(1, -1);
      const star = pattern.indexOf('*');
      return star < 0 ? pattern === specifier
        : specifier.startsWith(pattern.slice(0, star)) && specifier.endsWith(pattern.slice(star + 1));
    }).flatMap(symbol => (symbol.declarations ?? []).map(declaration => declaration.getSourceFile().fileName));
  }
  function edge(importer, dependency) {
    if (dependency) graph.get(name(analysis.getSourceFile(dependency)?.fileName ?? dependency))?.add(name(importer));
  }

  for (const file of sources) {
    analysis.forEachResolvedModule((resolution, specifier) => {
      const resolved = resolution.resolvedModule?.resolvedFileName;
      const dependencies = resolved ? [resolved] : moduleFiles(specifier);
      if (!dependencies.length) reasons.add(`${side}: unresolved ${specifier} in ${name(file.fileName)}`);
      for (const dependency of dependencies) edge(file.fileName, dependency);
    }, file);
    analysis.forEachResolvedTypeReferenceDirective((resolution, specifier) => {
      if (!resolution.resolvedTypeReferenceDirective) reasons.add(`${side}: unresolved type ${specifier} in ${name(file.fileName)}`);
      edge(file.fileName, resolution.resolvedTypeReferenceDirective?.resolvedFileName);
    }, file);
    for (const reference of file.referencedFiles) {
      const dependency = path.resolve(path.dirname(file.fileName), reference.fileName);
      if (!analysis.getSourceFile(dependency)) reasons.add(`${side}: unresolved path reference in ${name(file.fileName)}`);
      edge(file.fileName, dependency);
    }
    if (!ts.isExternalModule(file) || file.isDeclarationFile || file.moduleAugmentations?.length) {
      ambient.add(name(file.fileName));
    }

    let catches = 0;
    function checkDynamic(node) {
      if (ts.isCatchClause(node) && !node.block.statements.length) catches++;
      if (ts.isCallExpression(node)) {
        const dynamicImport = node.expression.kind === ts.SyntaxKind.ImportKeyword;
        const requireCall = ts.isIdentifier(node.expression) && node.expression.text === 'require';
        if (dynamicImport || requireCall) {
          const argument = node.arguments[0];
          if (!argument || !ts.isStringLiteralLike(argument)
              || !analysis.getResolvedModuleFromModuleSpecifier(argument, file)?.resolvedModule) {
            reasons.add(`${side}: untracked import or require in ${name(file.fileName)}`);
          }
        }
      }
      ts.forEachChild(node, checkDynamic);
    }
    checkDynamic(file);
    if (changed.has(name(file.fileName))) {
      const checker = analysis.getTypeChecker();
      const mod = checker.getSymbolAtLocation(file);
      signals.set(name(file.fileName), {
        catches, printed: printer.printFile(file),
        ...functionSignals(ts, analysis, file, printer, name(file.fileName)),
        exports: new Set(mod ? checker.getExportsOfModule(mod).map(s => s.name) : []),
      });
    }
  }

  const contracts = new Map();
  if (compareContracts && sources.length) {
    const declarations = program({
      ...parsed.options, noEmit: false, noEmitOnError: false, declaration: true,
      emitDeclarationOnly: true, declarationMap: false, removeComments: true, outFile: undefined,
    });
    for (const file of declarations.getSourceFiles().filter(file => graph.has(name(file.fileName)))) {
      if (file.isDeclarationFile) {
        contracts.set(name(file.fileName), ts.createPrinter({ removeComments: true }).printFile(file));
      } else if (ts.isExternalModule(file) || sourceFile.test(file.fileName)) {
        const emitted = declarations.emit(file, (_file, text) => {
          contracts.set(name(file.fileName), text.replace(/\r\n/g, '\n'));
        }, undefined, true);
        if (emitted.emitSkipped || !contracts.has(name(file.fileName))) {
          reasons.add(`${side}: declaration emit unavailable for ${name(file.fileName)}`);
        }
      }
    }
  }
  return { diagnostics, contracts, graph, ambient, signals, references: parsed.projectReferences ?? [] };
}

function workspaceSnapshot(ts, system, root, configs, reasons, side, changed) {
  const pending = [...configs], seen = new Set(), diagnostics = new Map();
  const contracts = new Map(), graph = new Map(), signals = new Map(), ambient = new Set();
  while (pending.length) {
    const config = pending.shift();
    const relative = path.relative(root, config);
    if (!relative || relative === '..' || relative.startsWith('..' + path.sep)) {
      reasons.add(`${side}: project outside the worktree: ${relative}`);
      continue;
    }
    if (seen.has(config)) continue;
    seen.add(config);
    const current = snapshot(ts, system, root, config, reasons, side, changed);
    pending.push(...current.references.map(ts.resolveProjectReferencePath));
    const counts = new Map();
    for (const item of current.diagnostics) {
      const key = JSON.stringify(item);
      const count = (counts.get(key) ?? 0) + 1;
      counts.set(key, count);
      if (count > (diagnostics.get(key)?.length ?? 0)) {
        if (!diagnostics.has(key)) diagnostics.set(key, []);
        diagnostics.get(key).push(item);
      }
    }
    for (const [file, contract] of current.contracts) {
      if (contracts.has(file) && contracts.get(file) !== contract) {
        reasons.add(`${side}: declaration output differs across projects for ${file}`);
      } else {
        contracts.set(file, contract);
      }
    }
    for (const [file, importers] of current.graph) {
      if (!graph.has(file)) graph.set(file, new Set());
      for (const importer of importers) graph.get(file).add(importer);
    }
    for (const [file, signal] of current.signals) {
      if (!signals.has(file)) signals.set(file, signal);
      else {
        const previous = signals.get(file);
        for (const symbol of signal.exports) previous.exports.add(symbol);
        const risks = new Map([...previous.risks, ...signal.risks].map(item => [JSON.stringify(item), item]));
        previous.risks = [...risks.values()];
      }
    }
    for (const file of current.ambient) ambient.add(file);
  }
  return { projects: [...seen].map(config => path.relative(root, config)), diagnostics: [...diagnostics.values()].flat(),
    contracts, graph, ambient, signals };
}

function subtractDiagnostics(left, right) {
  const key = d => JSON.stringify([d.file, d.code, d.category, d.message]);
  const counts = new Map();
  for (const d of right) counts.set(key(d), (counts.get(key(d)) ?? 0) + 1);
  return left.filter(d => {
    const count = counts.get(key(d)) ?? 0;
    if (count) counts.set(key(d), count - 1);
    return count === 0;
  });
}

function review(root, configs, base) {
  const git = (...args) => execFileSync('git', ['--no-optional-locks', ...args], {
    cwd: root, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024,
  });
  const lines = output => output.split('\0').filter(Boolean);
  if (fs.realpathSync(git('rev-parse', '--show-toplevel').trimEnd()) !== root) {
    throw new Error('--root must be the Git worktree root');
  }
  const revision = git('rev-parse', '--verify', '--end-of-options', `${base}^{commit}`).trim();
  const changed = new Set([
    ...lines(git('diff', '--name-only', '-z', '--no-renames', '--no-ext-diff', revision, '--')),
    ...lines(git('ls-files', '--others', '--exclude-standard', '-z')),
  ].sort());
  const tree = new Map(lines(git('ls-tree', '-r', '-z', revision)).map(entry => {
    const tab = entry.indexOf('\t');
    const [mode, , blob] = entry.slice(0, tab).split(' ');
    return [entry.slice(tab + 1), { mode, blob }];
  }));
  const ts = loadCompiler(root, configs[0]);
  const reasons = new Set();
  for (const file of changed) {
    const stat = fs.lstatSync(path.join(root, file), { throwIfNoEntry: false });
    if (stat && !stat.isFile()) reasons.add(`Unsupported worktree entry: ${file}`);
  }
  if (git('ls-files', '--unmerged', '-z')) reasons.add('Git index has unresolved merges');
  const baseSystem = changed.size ? baselineSystem(ts, root, changed, tree, git, reasons) : ts.sys;
  const after = workspaceSnapshot(ts, ts.sys, root, configs, reasons, 'worktree', changed);
  const baseline = changed.size ? workspaceSnapshot(ts, baseSystem, root, configs, reasons, 'base', changed) : after;
  const review = { removedExports: [], emptyCatchIncrease: [], samePrintedSource: [], behaviorChanges: [], risks: [] };
  const supportedMigrations = new Set();
  for (const file of changed) {
    if (!/(?:^|\/)migrations\/.*\.sql$/i.test(file)) continue;
    const absolute = path.join(root, file);
    const stat = fs.lstatSync(absolute, { throwIfNoEntry: false });
    if (stat && (stat.size > 1024 * 1024 || !stat.isFile())) continue;
    const old = baseSystem.readFile(absolute);
    const current = ts.sys.readFile(absolute);
    if (old?.length > 1024 * 1024 || current?.length > 1024 * 1024) continue;
    supportedMigrations.add(file);
    review.risks.push(...introduced(migrationRisks(file, current), migrationRisks(file, old)));
    reasons.add(`SQL migration syntax checked for known operations; integration coverage unknown: ${file}`);
  }
  for (const file of changed) {
    const old = baseline.signals.get(file), current = after.signals.get(file);
    const previous = old?.functions ?? new Map(), next = current?.functions ?? new Map();
    for (const key of [...new Set([...previous.keys(), ...next.keys()])].sort()) {
      if (previous.get(key) === null || next.get(key) === null) continue;
      const before = previous.get(key), after = next.get(key);
      const headersMatch = before?.header === after?.header;
      let index = 0;
      while (before?.body[index] && after?.body[index] && before.body[index].text === after.body[index].text) index++;
      if (headersMatch && index === before?.body.length && index === after?.body.length) continue;
      review.behaviorChanges.push({
        file, symbol: (after ?? before).symbol, kind: before && after ? 'changed' : after ? 'added' : 'removed',
        confidence: 'syntax', verified: false,
        before: (headersMatch ? before?.body[index]?.location : null) ?? before?.location ?? null,
        after: (headersMatch ? after?.body[index]?.location : null) ?? after?.location ?? null,
      });

    }
    const keyRisk = risk => ({ ...risk, key: JSON.stringify([risk.rule, risk.symbol, risk.key]) });
    review.risks.push(...introduced((current?.risks ?? []).map(keyRisk), (old?.risks ?? []).map(keyRisk)));
    if (old && current && old.printed === current.printed) review.samePrintedSource.push(file);
    const count = (current?.catches ?? 0) - (old?.catches ?? 0);
    if (count > 0) review.emptyCatchIncrease.push({ file, count });
    if (current || !fs.existsSync(path.join(root, file))) {
      for (const symbol of old?.exports ?? []) {
        if (!current?.exports.has(symbol)) review.removedExports.push({ file, symbol });
      }
    }
  }
  const contracts = [];
  for (const file of [...new Set([...baseline.contracts.keys(), ...after.contracts.keys()])].sort()) {
    const old = baseline.contracts.get(file) ?? null;
    const current = after.contracts.get(file) ?? null;
    if (old !== current) contracts.push({
      file, kind: old === null ? 'added' : current === null ? 'removed' : 'changed',
      before: old, after: current,
    });
  }

  for (const file of changed) {
    if (!supportedMigrations.has(file) && (!sourceFile.test(file) || (!baseline.graph.has(file) && !after.graph.has(file)))) {
      reasons.add(`Change outside the supported source graph: ${file}`);
    }
  }
  const impacted = new Set([...changed, ...contracts.map(contract => contract.file)]);
  for (const file of impacted) {
    for (const graph of [baseline.graph, after.graph]) {
      for (const importer of graph.get(file) ?? []) impacted.add(importer);
    }
  }
  for (const file of impacted) {
    if (baseline.ambient.has(file) || after.ambient.has(file)) {
      reasons.add(`Impacted global script, declaration or module augmentation: ${file}`);
    }
  }
  const discovered = [...after.graph.keys()].filter(file => testFile.test(file)).sort();
  if (changed.size) {
    const excluded = lines(git('ls-files', '--cached', '--others', '--exclude-standard', '-z'))
      .filter(file => testFile.test(file) && !after.graph.has(file) && ts.sys.fileExists(path.join(root, file)));
    if (excluded.length) reasons.add(`Conventional test files outside the worktree project: ${new Set(excluded).size}`);
  }
  const selected = discovered.filter(file => impacted.has(file));
  if (changed.size && !discovered.length) reasons.add('No test files discovered in the worktree project');

  return {
    root, project: path.relative(root, configs[0]), projects: after.projects, base: revision, typescript: ts.version,
    changed: [...changed], incomplete: reasons.size > 0, reasons: [...reasons].sort(),
    coverage: { baseFiles: baseline.graph.size, worktreeFiles: after.graph.size },
    diagnostics: {
      baseCount: baseline.diagnostics.length, worktreeCount: after.diagnostics.length,
      added: subtractDiagnostics(after.diagnostics, baseline.diagnostics),
      removed: subtractDiagnostics(baseline.diagnostics, after.diagnostics),
    },
    contracts, review: { ...review, risks: review.risks.map(({ key, ...risk }) => risk) },
    tests: { discovered, selected, recommendation: reasons.size ? 'full' : 'selected' },
  };
}

try {
  const options = new Map(), projects = [];
  const args = process.argv.slice(2);
  for (let i = 0; i < args.length; i += 2) {
    if (!flags.includes(args[i]) || (args[i] !== '--project' && options.has(args[i])) || !args[i + 1] || args[i + 1].startsWith('--')) {
      throw new Error('Usage: node scripts/semantic-review.cjs --root DIR [--project tsconfig.json ...] --base HEAD');
    }
    if (args[i] === '--project') projects.push(args[i + 1]);
    else options.set(args[i], args[i + 1]);
  }
  const root = fs.realpathSync(options.get('--root') ?? process.cwd());
  const configs = (projects.length ? projects : ['tsconfig.json']).map(project => path.resolve(root, project));
  console.log(JSON.stringify(review(root, configs, options.get('--base') ?? 'HEAD'), null, 2));
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
