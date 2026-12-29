"""Isolated compiler evidence for project doctor and managed TypeScript indexing."""

import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile


BACKENDS = {
    ".c": ("c", "clangd"),
    ".cpp": ("cpp", "clangd"),
    ".cc": ("cpp", "clangd"),
    ".cxx": ("cpp", "clangd"),
    ".swift": ("swift", "sourcekit-lsp"),
    ".rs": ("rust", "rust-analyzer"),
    ".ts": ("typescript", "typescript"),
    ".tsx": ("typescriptreact", "typescript"),
    ".mts": ("typescript", "typescript"),
    ".cts": ("typescript", "typescript"),
}
MAX_SOURCE = 2 * 1024 * 1024
MAX_FRAME = 16 * 1024 * 1024


def send(process, **fields):
    body = json.dumps(dict(jsonrpc="2.0", **fields)).encode()
    process.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    process.stdin.flush()


def receive(process, *, reply_id=None, diagnostic_uri=None, settings=None):
    while True:
        length = 0
        for _ in range(32):
            header = process.stdout.readline(4096)
            if not header:
                raise ValueError(f"language server closed stdout (exit {process.poll()})")
            if header in (b"\r\n", b"\n"):
                break
            if header.lower().startswith(b"content-length:"):
                length = int(header.partition(b":")[2])
        else:
            raise ValueError("invalid language server headers")
        if not 0 < length <= MAX_FRAME:
            raise ValueError("invalid language server frame size")
        message = json.loads(process.stdout.read(length))
        method = message.get("method")
        if method:
            if "id" in message:
                if method == "workspace/configuration":
                    send(process, id=message["id"],
                         result=[settings or {} for _ in message["params"]["items"]])
                else:
                    send(process, id=message["id"], error={"code": -32601, "message": "Unsupported"})
            if diagnostic_uri and method == "textDocument/publishDiagnostics":
                params = message["params"]
                if params.get("uri") == diagnostic_uri and params.get("version") in (None, 1):
                    return params["diagnostics"]
        elif reply_id is not None and message.get("id") == reply_id:
            if "error" in message:
                raise ValueError(message["error"].get("message", "language server request failed"))
            return message.get("result")


def deadline(*_):
    raise TimeoutError("language server deadline exceeded")


def query(command, workspace, document, language, source, backend, kind, env):
    flags = ["--enable-config=0", "--background-index=0", "--clang-tidy=0"] if backend == "clangd" else []
    settings = {}
    if backend == "rust-analyzer":
        settings = {
            "detachedFiles": [str(document)],
            "cargo": {"buildScripts": {"enable": False}, "sysroot": None},
            "procMacro": {"enable": False},
            "checkOnSave": False,
        }
    text_capabilities = {"documentSymbol": {"hierarchicalDocumentSymbolSupport": True}}
    if kind == "diagnostics":
        text_capabilities["diagnostic"] = {}
    previous_handler = signal.signal(signal.SIGALRM, deadline)
    try:
        with subprocess.Popen([command, *flags], cwd=workspace, env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              start_new_session=True) as process:
            signal.alarm(20)
            try:
                send(process, id=1, method="initialize", params={
                    "processId": os.getpid(),
                    "rootUri": workspace.as_uri(),
                    "capabilities": {"textDocument": text_capabilities},
                    "initializationOptions": settings,
                })
                capabilities = receive(process, reply_id=1, settings=settings)["capabilities"]
                send(process, method="initialized", params={})
                uri = document.as_uri()
                params = {"textDocument": {"uri": uri}}
                send(process, method="textDocument/didOpen", params={"textDocument": {
                    "uri": uri, "languageId": language, "version": 1, "text": source,
                }})
                if kind == "diagnostics" and not capabilities.get("diagnosticProvider"):
                    return receive(process, diagnostic_uri=uri, settings=settings)
                method = "documentSymbol" if kind == "symbols" else "diagnostic"
                send(process, id=2, method=f"textDocument/{method}", params=params)
                result = receive(process, reply_id=2, settings=settings)
                return (result or []) if kind == "symbols" else result["items"]
            finally:
                signal.alarm(0)
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
    finally:
        signal.signal(signal.SIGALRM, previous_handler)


TYPESCRIPT_QUERY = r"""
const [library, file, query] = process.argv.slice(1);
const ts = require(library);
const fs = require("node:fs");
const path = require("node:path");
const batch = query === "batch-calls";
const root = file;
const request = batch && JSON.parse(fs.readFileSync(0, "utf8"));
const indexed = batch && new Set(request.files);
const sources = new Map();
let sourceBytes = 0;
const options = { noResolve: !batch, noEmit: true, types: [], strict: true,
                  moduleResolution: ts.ModuleResolutionKind.Node10, jsx: ts.JsxEmit.Preserve };
const relative = name => path.relative(root, name);
const libDir = path.dirname(library);
function snapshot(name) {
  if (!batch) return ts.sys.readFile(name);
  if (path.dirname(name) === libDir && /^lib\.[\w.]+\.d\.ts$/.test(path.basename(name))
      && fs.existsSync(name) && fs.realpathSync(name) === name) return ts.sys.readFile(name);
  const key = relative(name);
  if (!indexed.has(key) || path.resolve(root, key) !== name) return undefined;
  if (!sources.has(key)) {
    if (sources.size >= 128 || fs.realpathSync(name) !== name || !fs.statSync(name).isFile())
      throw Error("unsafe or excessive TypeScript inputs");
    const fd = fs.openSync(name, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW | fs.constants.O_NONBLOCK);
    try {
      if (!fs.fstatSync(fd).isFile()) throw Error("expected a regular TypeScript input");
      const buffer = Buffer.alloc(Math.min(2 * 1024 * 1024, 8 * 1024 * 1024 - sourceBytes) + 1);
      let size = 0;
      while (size < buffer.length) {
        const n = fs.readSync(fd, buffer, size, buffer.length - size);
        if (!n) break;
        size += n;
      }
      if (size === buffer.length) throw Error("TypeScript input byte limit exceeded");
      sourceBytes += size;
      sources.set(key, new TextDecoder("utf-8", {fatal: true, ignoreBOM: true}).decode(buffer.subarray(0, size)));
    } finally { fs.closeSync(fd); }
  }
  return sources.get(key);
}
const projectHost = {
  useCaseSensitiveFileNames: () => true,
  getCurrentDirectory: () => root,
  fileExists: name => indexed.has(relative(name)),
  readFile: snapshot,
};
const service = ts.createLanguageService({
  ...(batch ? projectHost : ts.sys),
  getCompilationSettings: () => options,
  getScriptFileNames: () => batch ? request.queries.map(name => path.join(root, name)) : [file],
  getScriptVersion: () => "0",
  getScriptSnapshot: name => {
    const text = snapshot(name);
    return text === undefined ? undefined : ts.ScriptSnapshot.fromString(text);
  },
  ...(batch && {resolveModuleNames: (names, containingFile) => names.map(name =>
    /^\.\.?(?:\/|$)/.test(name)
      ? ts.resolveModuleName(name, containingFile, options, projectHost).resolvedModule
      : undefined)}),
  getDefaultLibFileName: () => ts.getDefaultLibFilePath(options)
});
function range(document, start, length) {
  function position(offset) {
    const { line, character } = document.getLineAndCharacterOfPosition(offset);
    return { line, character };
  }
  return { start: position(start), end: position(start + length) };
}
function symbol(item) {
  const { start, length } = item.spans[0];
  return { name: item.text, kind: item.kind, range: range(service.getProgram().getSourceFile(file), start, length),
           children: (item.childItems || []).map(symbol) };
}
function calls(file) {
  const program = service.getProgram();
  const fileNode = program.getSourceFile(file);
  if (!fileNode || program.getSyntacticDiagnostics(fileNode).length) {
    if (batch) return null;
    throw Error("invalid syntax");
  }
  const checker = program.getTypeChecker();
  const errors = program.getSemanticDiagnostics(fileNode).filter(d => d.category === ts.DiagnosticCategory.Error);
  const result = [];
  function visit(node) {
    if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)) {
      const {expression: receiver, name} = node.expression;
      const fresh = ts.isNewExpression(receiver);
      const id = fresh ? receiver.expression : receiver;
      const decl = checker.getResolvedSignature(node)?.declaration;
      let owner = ts.isIdentifier(id) && checker.getSymbolAtLocation(id);
      if (batch && owner && owner.flags & ts.SymbolFlags.Alias) owner = checker.getAliasedSymbol(owner);
      const members = checker.getSymbolAtLocation(name)?.declarations;
      const target = decl?.getSourceFile();
      if (decl && ts.isMethodDeclaration(decl) && decl.body && ts.isIdentifier(decl.name)
          && ts.isClassDeclaration(decl.parent)
          && (target === fileNode || (batch && ts.isExternalModule(fileNode) && ts.isExternalModule(target)
              && sources.has(relative(target.fileName)) && !program.getSyntacticDiagnostics(target).length))
          && owner?.declarations?.length === 1 && owner.declarations[0] === decl.parent
          && members?.length === 1 && members[0] === decl
          && Boolean(ts.getCombinedModifierFlags(decl) & ts.ModifierFlags.Static) !== fresh
          && !ts.getDecorators(decl)?.length && !ts.getDecorators(decl.parent)?.length
          && !errors.some(e => e.start == null || (e.start < node.end && e.start + e.length > node.getStart()))) {
        result.push({name:name.text, range:range(fileNode,name.getStart(),name.getWidth()),
                     definition:range(target,decl.name.getStart(),decl.name.getWidth()),
                     ...(batch && {path:relative(file), definition_path:relative(target.fileName)})});
      }
    }
    if (!batch || result.length <= 100) ts.forEachChild(node,visit);
  }
  visit(fileNode);
  return result;
}
if (batch) {
  service.getProgram();
  const items = [];
  let failed = 0;
  for (const name of request.queries) {
    const found = calls(path.join(root, name));
    if (!found || found.length > 100) failed++;
    else items.push(...found);
  }
  process.stdout.write(JSON.stringify({sources:Object.fromEntries(sources), items, failed}));
} else {
  const items = query === "calls" ? calls(file) : query === "symbols"
    ? (service.getNavigationTree(file).childItems || []).map(symbol)
    : [...service.getSyntacticDiagnostics(file), ...(query === "syntax" ? [] : service.getSemanticDiagnostics(file))]
        .map(diagnostic => ({
          message: ts.flattenDiagnosticMessageText(diagnostic.messageText, "\n"),
          code: diagnostic.code,
          category: ts.DiagnosticCategory[diagnostic.category],
          range: range(service.getProgram().getSourceFile(file), diagnostic.start, diagnostic.length)
        }));
  process.stdout.write(JSON.stringify(items));
}
"""


def tool_on_path(name, search_path, root):
    command = shutil.which(name, path=search_path)
    if command and not Path(command).resolve().is_relative_to(root):
        return command
    return None


def external_path(root):
    return os.pathsep.join(str(entry) for entry in map(Path, os.get_exec_path())
                           if entry.is_absolute() and not entry.resolve().is_relative_to(root))


def typescript_library(root, search_path):
    tsc = tool_on_path("tsc", search_path, root)
    if tsc:
        library = (Path(tsc).resolve().parent.parent / "lib" / "typescript.js").resolve()
        if library.is_file() and not library.is_relative_to(root):
            return library


def run_typescript(command, library, file, query, workspace, search_path, request=None, timeout=4):
    env = {key: value for key, value in os.environ.items()
           if key not in ("NODE_OPTIONS", "NODE_PATH")}
    env["PATH"] = search_path
    result = subprocess.run([command, "-e", TYPESCRIPT_QUERY, str(library), str(file), query],
                            cwd=workspace, env=env, input=request, capture_output=True, timeout=timeout)
    if result.returncode:
        raise ValueError(result.stderr.decode(errors="replace")[:500] or "TypeScript query failed")
    return json.loads(result.stdout)


def batch_calls(root):
    root = root.resolve()
    search_path = external_path(root)
    node = tool_on_path("node", search_path, root)
    library = typescript_library(root, search_path)
    if not node or not library:
        raise ValueError("Node and tsc on PATH outside root are required")
    request = sys.stdin.buffer.read(2 * MAX_SOURCE + 1)
    if len(request) > 2 * MAX_SOURCE:
        raise ValueError("TypeScript manifest exceeds 4 MiB")
    manifest = json.loads(request)
    files, queries = manifest["files"], manifest["queries"]
    if len(files) > 20000 or not 1 <= len(queries) <= 64 or not set(queries) <= set(files):
        raise ValueError("invalid TypeScript manifest")
    for name in files:
        file = Path(name)
        if file.is_absolute() or ".." in file.parts or file.as_posix() != name or file.suffix not in (".ts", ".tsx"):
            raise ValueError("expected repository-relative TypeScript inputs")
    with tempfile.TemporaryDirectory(prefix="cgrx-compiler-") as directory:
        workspace = Path(directory).resolve()
        if workspace.is_relative_to(root):
            raise ValueError("compiler workspace must be outside root")
        return run_typescript(node, library, root, "batch-calls", workspace, search_path, request)


def check_sources(args):
    root = args.root.resolve()
    specs = {
        "clangd": ("clang++", ["-std=c++20", "-I.", "-fsyntax-only"], {".cpp", ".cc", ".cxx", ".h", ".hpp", ".hh", ".inl"}),
        "rust-analyzer": ("rustc", ["--edition=2021", "--crate-type=lib", "--emit=metadata"], {".rs"}),
        "sourcekit-lsp": ("swiftc", ["-typecheck", "-parse-as-library"], {".swift"}),
    }
    backend = BACKENDS.get(args.file.suffix.lower(), (None, None))[1]
    if backend not in specs or args.index_stdin or len(args.source) >= 128:
        raise ValueError("expected a native entry point and at most 127 dependencies")
    tool, flags, suffixes = specs[backend]
    search = external_path(root)
    command = tool_on_path(tool, search, root)
    report = dict(backend=tool, query="check", scope="source-set", passed=None, status="unavailable")
    if not command:
        return report
    with tempfile.TemporaryDirectory(prefix="cgrx-check-") as directory:
        workspace = Path(directory).resolve()
        if workspace.is_relative_to(root):
            raise ValueError("compiler workspace must be outside root")
        paths = []
        remaining = 8 * 1024 * 1024
        for path in [args.file, *args.source]:
            file = root / path
            if (not file.is_relative_to(root) or file.resolve() != file or not file.is_file()
                    or file.suffix.lower() not in suffixes):
                raise ValueError("expected regular source files under root")
            with file.open("rb") as stream:
                data = stream.read(min(MAX_SOURCE, remaining) + 1)
            if len(data) > min(MAX_SOURCE, remaining):
                raise ValueError("source set exceeds size limit")
            remaining -= len(data)
            dest = workspace / file.relative_to(root)
            dest.parent.mkdir(parents=True, exist_ok=True)
            with dest.open("xb") as stream:
                stream.write(data)
            paths.append(str(dest))
        # Rust follows mod declarations and clang follows includes from the entry point.
        inputs = paths if tool == "swiftc" else paths[:1]
        try:
            result = subprocess.run([command, *flags, *inputs], cwd=workspace, timeout=20,
                                    env=dict(os.environ, PATH=search), stdin=subprocess.DEVNULL,
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except subprocess.TimeoutExpired:
            return dict(report, status="inconclusive", reason="compiler timeout")
        return dict(report, status="observed", files=len(paths), passed=result.returncode == 0,
                    exit_code=result.returncode)


def evidence(args):
    if args.query == "check":
        return check_sources(args)
    if args.source:
        raise ValueError("--source requires --query check")
    root = args.root.resolve()
    file = args.file if args.index_stdin else args.file.resolve()
    if args.index_stdin:
        if file.is_absolute() or ".." in file.parts:
            raise ValueError("expected a repository-relative source path")
        relative = file
    else:
        if not file.is_relative_to(root) or not file.is_file():
            raise ValueError("expected a source file under root")
        relative = file.relative_to(root)
    if file.suffix.lower() not in BACKENDS:
        raise ValueError("unsupported compiler evidence source extension")
    if args.index_stdin:
        raw = sys.stdin.buffer.read(MAX_SOURCE + 1)
    else:
        with file.open("rb") as stream:
            raw = stream.read(MAX_SOURCE + 1)
    if len(raw) > MAX_SOURCE:
        raise ValueError("source file exceeds 2 MiB")
    source = raw.decode("utf-8")
    language, backend = BACKENDS[file.suffix.lower()]
    if args.query in ("calls", "syntax") and backend != "typescript":
        raise ValueError(f"{args.query} requires TypeScript")
    report = dict(backend=backend, path=relative.as_posix(), query=args.query,
                  scope="standalone-file", items=[], truncated=False)
    # Resolve tools before changing cwd and exclude project and relative PATH entries.
    search_path = external_path(root)
    command = tool_on_path("node" if backend == "typescript" else backend, search_path, root)
    if not command:
        return dict(report, status="unavailable", reason=f"{backend} runtime is not available on PATH outside root")
    if backend == "typescript":
        library = typescript_library(root, search_path)
        if not library:
            return dict(report, status="unavailable", reason="a TypeScript npm installation with tsc on PATH is required")
    env = dict(os.environ, PATH=search_path)
    with tempfile.TemporaryDirectory(prefix="cgrx-compiler-") as directory:
        workspace = Path(directory).resolve()
        if workspace.is_relative_to(root):
            return dict(report, status="inconclusive", reason="compiler workspace must be outside root")
        document = workspace / file.name
        document.write_bytes(raw)
        try:
            if backend == "rust-analyzer":
                probe = subprocess.run([command, "--version"], cwd=workspace, env=env,
                                       capture_output=True, timeout=5)
                if probe.returncode:
                    reason = probe.stderr.decode(errors="replace").strip()[:500]
                    return dict(report, status="unavailable", reason=reason or "rust-analyzer version probe failed")
            if backend == "typescript":
                automatic = args.index_stdin and args.query in ("calls", "syntax") and env.get("CGRX_AUTO_COMPILER") == "1"
                items = run_typescript(command, library, document, args.query, workspace, search_path,
                                       timeout=4 if automatic else 20)
            else:
                items = query(command, workspace, document, language, source, backend, args.query, env)
            field = "message" if args.query in ("diagnostics", "syntax") else "name"
            if not isinstance(items, list) or not all(isinstance(item, dict) and field in item for item in items):
                raise ValueError(f"invalid {args.query} response")
            # Flat SymbolInformation contains the temporary URI. Return file-relative ranges.
            if args.query == "symbols":
                for item in items:
                    if "location" in item:
                        item["range"] = item.pop("location")["range"]
            return dict(report, status="observed", items=items[:args.limit],
                        truncated=len(items) > args.limit)
        except (OSError, ValueError, subprocess.TimeoutExpired, KeyError, TypeError) as error:
            return dict(report, status="inconclusive", reason=str(error)[:500])


def main():
    parser = argparse.ArgumentParser(prog="cgrx project-doctor compiler", description=__doc__)
    parser.add_argument("file", type=Path, nargs="?")
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument("--query", choices=("symbols", "diagnostics", "calls", "syntax", "check"), default="symbols")
    parser.add_argument("--source", type=Path, action="append", default=[])
    parser.add_argument("--limit", type=int, default=100)
    parser.add_argument("--index-stdin", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--batch-calls", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if not args.batch_calls and args.file is None:
        parser.error("file is required")
    if not 1 <= args.limit <= 1000:
        parser.error("--limit must be between 1 and 1000")
    try:
        print(json.dumps(batch_calls(args.root) if args.batch_calls else evidence(args)))
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
