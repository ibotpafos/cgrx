//! Opt-in local candidate retrieval. Only the persisted graph supplies calls.
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Component, Path};

use cgrx_core::{Hash32, RelationKind, Scope, SymbolSelector};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Runtime, RuntimeError};

const MODEL: &str = "papr-embed-code-1-0.6b";
const SCHEMA: &str = "cgrx.papr-candidates.v1";
const TOP_K: usize = 5;
const CHECK_LIMIT: usize = 8;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    path: String,
    start_byte: usize,
    end_byte: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    schema: String,
    model: String,
    repo: String,
    revision: String,
    generation: u64,
    candidates: Vec<Candidate>,
    #[serde(default)]
    error: Option<ProviderError>,
    #[serde(default)]
    changed_paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProviderError {
    PaprIndexStale,
}

#[derive(Deserialize)]
struct Symbol {
    symbol: String,
    symbol_ref: String,
    span: Span,
}

#[derive(Deserialize)]
struct Span {
    start: usize,
}

impl Runtime {
    /// Read snapshot-bound semantic seeds, then trace only native static graph edges.
    pub fn papr_search_calls(&self, root: &Path, query: &str) -> Result<Value, RuntimeError> {
        let socket = env::var_os("CGRX_PAPR_SOCKET")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                RuntimeError::new(
                    "cgrx.papr_unavailable",
                    "local Papr provider not configured",
                )
            })?;
        let root = root.canonicalize().map_err(|_| {
            RuntimeError::new(
                "cgrx.papr_unavailable",
                "local Papr repository not available",
            )
        })?;
        let snapshot = self.snapshot();
        let request = json!({"schema": SCHEMA, "model":MODEL, "repo":root,
                             "revision":snapshot.repo_revision,
                             "generation":snapshot.graph_generation, "query":query});
        let reply = exchange(Path::new(&socket), &request).map_err(|_| {
            RuntimeError::new(
                "cgrx.papr_provider",
                "no valid reply from the local Papr provider",
            )
        })?;
        if reply.schema != SCHEMA
            || reply.model != MODEL
            || Path::new(&reply.repo) != root
            || reply.revision != snapshot.repo_revision
            || reply.generation != snapshot.graph_generation
            || reply.candidates.len() > TOP_K
            || reply.changed_paths.len() > 64
            || reply.changed_paths.iter().any(|p| !relative(p))
            || reply
                .candidates
                .iter()
                .any(|c| !relative(&c.path) || c.start_byte >= c.end_byte)
        {
            return Err(RuntimeError::new(
                "cgrx.papr_stale",
                "Papr candidates do not match the active snapshot or contract",
            ));
        }
        if matches!(reply.error, Some(ProviderError::PaprIndexStale)) {
            return Err(RuntimeError::new(
                "cgrx.papr_index_stale",
                "Papr vectors are stale for this repository; retry after incremental refresh",
            ));
        }
        // The graph overlay may have been evicted or may predate an edit or
        // revert even though the provider's new index is already available.
        for path in &reply.changed_paths {
            let expected = self.stored.path_hashes.get(path);
            let actual = match root.join(path).canonicalize() {
                Ok(file) if file.starts_with(&root) => {
                    // Indexed sources are capped at index time; a file that
                    // grew past the cap since then is stale by definition.
                    // Hashing it whole would allocate unboundedly here.
                    let capped = fs::metadata(&file)
                        .map(|metadata| metadata.len() <= super::MAX_INDEXED_SOURCE_BYTES)
                        .unwrap_or(false);
                    if capped {
                        fs::read(file).map(|bytes| Some(Hash32(*blake3::hash(&bytes).as_bytes())))
                    } else {
                        Ok(Some(Hash32([0; 32])))
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                _ => Err(std::io::Error::other("cannot resolve scoped Papr source")),
            };
            if actual.as_ref().ok().map(Option::as_ref) != Some(expected) {
                return Err(RuntimeError::new(
                    "cgrx.papr_graph_stale",
                    "graph does not yet match the incrementally refreshed Papr source",
                ));
            }
        }
        let scope = Scope {
            include: vec!["**".into()],
            exclude: vec![],
            relation_kinds: vec![RelationKind::Calls],
            max_depth: 1,
        };
        let mut checked = Vec::new();
        let mut skipped = Vec::new();
        let mut seen = BTreeSet::new();
        let mut outlines = BTreeMap::<&str, Option<(usize, Vec<Symbol>)>>::new();
        for (i, candidate) in reply.candidates.iter().enumerate() {
            if checked.len() == CHECK_LIMIT {
                break;
            }
            let path = candidate.path.as_str();
            let entry = outlines.entry(path).or_insert_with(|| {
                let hash = self.stored.path_hashes.get(path)?;
                let file = root.join(path).canonicalize().ok()?;
                if !file.starts_with(&root) {
                    return None;
                }
                if fs::metadata(&file)
                    .map(|metadata| metadata.len() > super::MAX_INDEXED_SOURCE_BYTES)
                    .unwrap_or(true)
                {
                    return None;
                }
                let source = fs::read(file).ok()?;
                if &Hash32(*blake3::hash(&source).as_bytes()) != hash {
                    return None;
                }
                let outline = self.get_outline(path, 500).ok()?;
                let mut symbols: Vec<Symbol> =
                    serde_json::from_value(outline["symbols"].clone()).ok()?;
                symbols.retain(|symbol| declaration(path, &source, symbol.span.start));
                Some((source.len(), symbols))
            });
            let Some((_, symbols)) = entry
                .as_ref()
                .filter(|(size, _)| candidate.end_byte <= *size)
            else {
                skipped.push(json!({"rank":i+1,"reason":"source_unavailable_or_stale"}));
                continue;
            };
            let begin = symbols.partition_point(|s| s.span.start < candidate.start_byte);
            let end = symbols.partition_point(|s| s.span.start < candidate.end_byte);
            let preceding = begin.checked_sub(1).filter(|_| {
                symbols
                    .get(begin)
                    .is_none_or(|s| s.span.start != candidate.start_byte)
            });
            let selected = symbols[begin..end]
                .iter()
                .chain(preceding.map(|j| &symbols[j]));
            for symbol in selected.take(CHECK_LIMIT) {
                if checked.len() == CHECK_LIMIT {
                    break;
                }
                if !seen.insert(symbol.symbol_ref.clone()) {
                    continue;
                }
                let trace = self.trace_path_selected(
                    SymbolSelector {
                        symbol: &symbol.symbol,
                        path: Some(path),
                        symbol_ref: Some(&symbol.symbol_ref),
                    },
                    "callees",
                    1,
                    &scope,
                    50,
                )?;
                checked.push(
                    json!({"rank":i+1, "caller":trace["root"], "callees":trace["nodes"],
                                    "total":trace["total"], "truncated":trace["truncated"]}),
                );
            }
        }
        Ok(
            json!({"model":MODEL,"snapshot":snapshot,"candidates":reply.candidates,
                  "checked":checked,"skipped":skipped,"check_limit":CHECK_LIMIT,
                  "verification":"direct_static_calls"}),
        )
    }
}

fn relative(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn declaration(path: &str, source: &[u8], offset: usize) -> bool {
    let Some(prefix) = source.get(offset.saturating_sub(160)..offset) else {
        return false;
    };
    let prefix = String::from_utf8_lossy(prefix);
    let text = prefix.trim_end();
    let last = text.split_whitespace().next_back();
    match Path::new(path).extension().and_then(|x| x.to_str()) {
        Some("rs") => last == Some("fn"),
        Some("ts" | "tsx") => {
            matches!(last, Some("function" | "function*"))
                || text
                    .strip_suffix('*')
                    .and_then(|s| s.split_whitespace().next_back())
                    == Some("function")
        }
        Some("go") => {
            last == Some("func")
                || text.rsplit_once("func ").is_some_and(|(_, receiver)| {
                    receiver.starts_with('(')
                        && receiver.ends_with(')')
                        && !receiver[1..receiver.len() - 1].contains(['(', ')', '\n'])
                })
        }
        _ => false,
    }
}

#[cfg(unix)]
fn exchange(socket: &Path, request: &Value) -> std::io::Result<Reply> {
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    let timeout = Duration::from_secs(3);
    // Overall deadline across attempts and reads: per-read socket timeouts
    // restart on every chunk, so a trickling provider would otherwise block
    // the call (and the dispatcher) indefinitely.
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut attempt = 1;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::Error::new(
                ErrorKind::TimedOut,
                "Papr exchange deadline exceeded",
            ));
        }
        let phase_timeout = timeout.min(remaining);
        let mut stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(phase_timeout))?;
        stream.set_write_timeout(Some(phase_timeout))?;
        serde_json::to_writer(&mut stream, request)?;
        stream.write_all(b"\n")?;
        let mut bytes = Vec::new();
        let started = Instant::now();
        let read_result = loop {
            if Instant::now() >= deadline {
                break Err(std::io::Error::new(
                    ErrorKind::TimedOut,
                    "Papr exchange deadline exceeded",
                ));
            }
            let mut chunk = [0_u8; 4096];
            match stream.read(&mut chunk) {
                Ok(0) => break Ok(()),
                Ok(count) => {
                    bytes.extend_from_slice(&chunk[..count]);
                    if bytes.len() > 16_384 {
                        break Err(std::io::Error::other("Papr response exceeds limit"));
                    }
                }
                Err(error) => break Err(error),
            }
        };
        match read_result {
            Ok(()) => return Ok(serde_json::from_slice(&bytes)?),
            Err(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                let action = if attempt == 1 { "retry" } else { "fail" };
                eprintln!(
                    "PAPR_TIMEOUT reason=socket_read_timeout phase=read_reply attempt={attempt} max_attempts=2 timeout_ms={} elapsed_ms={} io_kind={:?} os_errno={:?} action={action}",
                    timeout.as_millis(),
                    started.elapsed().as_millis(),
                    error.kind(),
                    error.raw_os_error(),
                );
                if attempt == 1 && Instant::now() < deadline {
                    attempt += 1;
                    continue;
                }
                return Err(error);
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(not(unix))]
fn exchange(_socket: &Path, _request: &Value) -> std::io::Result<Reply> {
    Err(std::io::Error::other(
        "local Papr provider requires Unix sockets",
    ))
}

#[cfg(test)]
mod tests {
    use super::{declaration, relative};

    #[cfg(unix)]
    #[test]
    fn papr_retries_read_timeout_on_a_fresh_socket() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::time::{Duration, Instant};
        use std::{fs, thread};

        let path =
            std::path::PathBuf::from(format!("/tmp/cgrx-papr-retry-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let worker = thread::spawn(move || {
            let (first, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&first).read_line(&mut request).unwrap();
            thread::sleep(Duration::from_millis(3250));
            drop(first);
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(1);
            let mut second = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return false,
                }
            };
            second.set_nonblocking(false).unwrap();
            let mut retried = String::new();
            BufReader::new(&second).read_line(&mut retried).unwrap();
            assert_eq!(request, retried);
            second.write_all(br#"{"schema":"test","model":"test","repo":"/fixture","revision":"test","generation":7,"candidates":[]}"#).unwrap();
            true
        });
        let result = super::exchange(&path, &serde_json::json!({"fixture": true}));
        let retried = worker.join().unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(
            result
                .expect("reply must recover after read timeout")
                .generation,
            7
        );
        assert!(retried);
    }

    #[test]
    fn papr_checks_declarations_not_calls_or_unsafe_paths() {
        assert!(relative("modules/main.ts"));
        assert!(!relative("../main.ts"));
        assert!(!relative("/main.ts"));
        for (path, source, name) in [
            ("a.ts", "export async function load() {}", "load"),
            ("a.go", "func (s *App) Render() {}", "Render"),
            ("a.rs", "pub fn parse() {}", "parse"),
        ] {
            assert!(declaration(
                path,
                source.as_bytes(),
                source.find(name).unwrap()
            ));
        }
        assert!(!declaration("a.go", b"return s.Render()", 9));
    }
}
