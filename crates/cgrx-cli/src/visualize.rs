mod assets;
mod http;
mod pool;
mod projects;

use std::fs::File;
use std::io;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use cgrx_cli::{GraphDirection, GraphViewRequest, RiskBaseline, Runtime, RuntimeError};
use cgrx_core::{EvidenceSelector, RelationKind, Scope};
use serde_json::json;

use self::http::{HttpRequest, HttpResponse};
use super::{managed_state_path, open_managed_runtime};

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let options = Options::parse(args)?;
    let root = options
        .root
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, options.port))
        .map_err(|error| error.to_string())?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    let token = capability_token()?;
    let url = format!("http://127.0.0.1:{}/#token={token}", address.port());
    let directories = if options.projects_dirs.is_empty() {
        vec![root.parent().unwrap_or(&root).to_path_buf()]
    } else {
        options.projects_dirs
    };
    let server = projects::ProjectServer::new(root, directories, token)?;
    let connections = pool::Pool::new("cgrx-http", 8, 32)?;
    println!("visualizer_url={url}");
    io::stdout().flush().map_err(|error| error.to_string())?;
    if options.open_browser {
        open_browser(&url)?;
    }

    for connection in listener.incoming() {
        let mut connection = connection.map_err(|error| error.to_string())?;
        connection
            .set_read_timeout(Some(Duration::from_secs(3)))
            .map_err(|error| error.to_string())?;
        connection
            .set_write_timeout(Some(Duration::from_secs(3)))
            .map_err(|error| error.to_string())?;
        let server = std::sync::Arc::clone(&server);
        let rejected = connection.try_clone().map_err(|error| error.to_string())?;
        if !connections.submit(move || {
            let response = match HttpRequest::read(&mut connection) {
                Ok(request) => server.handle(&request),
                Err(response) => response,
            };
            // Disconnects affect only this connection, never other projects.
            let _ = response.write(&mut connection);
        }) {
            let mut rejected = rejected;
            let _ = rejected.set_write_timeout(Some(Duration::from_millis(20)));
            let _ = projects::overloaded().write(&mut rejected);
        }
    }
    Ok(())
}

struct Options {
    root: PathBuf,
    port: u16,
    open_browser: bool,
    projects_dirs: Vec<PathBuf>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut root = PathBuf::from(".");
        let mut port = 0_u16;
        let mut open_browser = true;
        let mut projects_dirs = Vec::new();
        let mut index = 0;
        while index < args.len() {
            match args[index].as_str() {
                "--root" | "--repo" => {
                    index += 1;
                    root = PathBuf::from(
                        args.get(index)
                            .ok_or_else(|| "--root requires a path".to_owned())?,
                    );
                }
                "--port" => {
                    index += 1;
                    port = args
                        .get(index)
                        .ok_or_else(|| "--port requires an integer".to_owned())?
                        .parse()
                        .map_err(|_| "--port must be an integer from 0 to 65535".to_owned())?;
                }
                "--projects-dir" => {
                    index += 1;
                    let path = PathBuf::from(
                        args.get(index)
                            .ok_or("--projects-dir requires a directory")?,
                    );
                    projects_dirs.push(path.canonicalize().map_err(|error| error.to_string())?);
                }
                "--no-open" => open_browser = false,
                argument => return Err(format!("unknown visualize argument {argument}")),
            }
            index += 1;
        }
        Ok(Self {
            root,
            port,
            open_browser,
            projects_dirs,
        })
    }
}

struct Visualizer {
    root: PathBuf,
    state: PathBuf,
    runtime: Runtime,
    risk_baseline: RiskBaseline,
    token: String,
}

impl Visualizer {
    fn handle(&mut self, request: &HttpRequest) -> HttpResponse {
        if !matches!(request.method.as_str(), "GET" | "HEAD") {
            return HttpResponse::json_error(
                405,
                "cgrx.method_not_allowed",
                "GET or HEAD required",
            )
            .with_header("Allow", "GET, HEAD");
        }
        let head = request.method == "HEAD";
        if request.path.starts_with("/api/") && request.header("x-cgrx-token") != Some(&self.token)
        {
            return HttpResponse::json_error(
                401,
                "cgrx.invalid_capability",
                "a valid X-CGRX-Token header is required",
            )
            .head(head);
        }
        if let Some(response) = static_response(&request.path) {
            return response.head(head);
        }
        let response = match request.path.as_str() {
            "/api/status" => self.status(),
            "/api/runtime-status" => self.api_result(self.runtime_status()),
            "/api/search" => self.api_result(self.search(request)),
            "/api/repository-graph" => self.api_result(self.runtime.repository_graph_format(
                &scope(request, 1),
                number(request, "node_limit", 20000).unwrap_or(0),
                number(request, "edge_limit", 120000).unwrap_or(0),
                request.query("format") == Some("compact"),
            )),
            "/api/edge-evidence" => {
                let snapshot = request
                    .query("snapshot")
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
                if snapshot.as_ref()
                    != Some(&serde_json::to_value(self.runtime.snapshot()).expect("snapshot"))
                {
                    HttpResponse::json_error(
                        409,
                        "cgrx.snapshot_mismatch",
                        "Reload the graph before requesting evidence",
                    )
                } else {
                    self.api_result(self.runtime.repository_edge_evidence(
                        request.query("source").unwrap_or(""),
                        request.query("target").unwrap_or(""),
                        request.query("relation").unwrap_or(""),
                    ))
                }
            }
            "/api/graph" => self.api_result(self.graph(request)),
            "/api/architecture" => self.api_result(self.architecture(request)),
            "/api/refactors" => self.api_result(self.refactors(request)),
            "/api/change-plan" => self.api_result(self.change_plan(request)),
            "/api/snippet" => self.api_result(self.snippet(request)),
            _ => HttpResponse::json_error(404, "cgrx.not_found", "route not found"),
        };
        response.head(head)
    }

    fn status(&mut self) -> HttpResponse {
        HttpResponse::json(json!({
            "snapshot":self.runtime.snapshot(),
            "repo":self.root,
            "graph":{
                "nodes":self.runtime.graph_node_count(),
                "edges":self.runtime.graph_edge_count()
            },
            "changed_paths":self.runtime.changed_paths(),
            "freshness":"WATCHED"
        }))
    }

    fn api_result(&self, result: Result<serde_json::Value, RuntimeError>) -> HttpResponse {
        match result {
            Ok(value) => HttpResponse::json(value),
            Err(error) => HttpResponse::json_error(400, error.code(), &error.to_string()),
        }
    }

    fn search(&self, request: &HttpRequest) -> Result<serde_json::Value, RuntimeError> {
        self.runtime.search_graph_filtered(
            required(request, "q")?,
            &scope(request, 1),
            number(request, "limit", 8)?,
            None,
            false,
        )
    }

    fn graph(&self, request: &HttpRequest) -> Result<serde_json::Value, RuntimeError> {
        let direction = match request.query("direction").unwrap_or("both") {
            "callers" => GraphDirection::Callers,
            "callees" => GraphDirection::Callees,
            "both" => GraphDirection::Both,
            _ => {
                return Err(RuntimeError::public(
                    "cgrx.invalid_arguments",
                    "direction must be callers, callees, or both",
                ));
            }
        };
        let depth = number::<u8>(request, "depth", 1)?;
        let evidence = match request.query("evidence").unwrap_or("static") {
            "static" => EvidenceSelector::Static,
            "observed" => EvidenceSelector::Observed,
            "all" => EvidenceSelector::All,
            _ => {
                return Err(RuntimeError::public(
                    "cgrx.invalid_arguments",
                    "evidence must be static, observed, or all",
                ));
            }
        };
        let environments = request
            .queries("environment")
            .map(str::to_owned)
            .collect::<Vec<_>>();
        self.runtime.graph_view_with_evidence(
            GraphViewRequest {
                symbol: required(request, "symbol")?.to_owned(),
                path: optional_path(request)?.map(str::to_owned),
                direction,
                depth,
                scope: scope(request, depth),
                node_limit: number(request, "node_limit", 80)?,
                edge_limit: number(request, "edge_limit", 160)?,
            },
            evidence,
            &environments,
        )
    }

    fn runtime_status(&self) -> Result<serde_json::Value, RuntimeError> {
        let status = self.runtime.runtime_evidence_status()?;
        let environments = self.runtime.runtime_evidence_environments()?;
        let insights = self.runtime.runtime_insights(
            &Scope {
                include: vec!["**".to_owned()],
                exclude: Vec::new(),
                relation_kinds: vec![RelationKind::Calls, RelationKind::Implements],
                max_depth: 4,
            },
            20,
        )?;
        Ok(
            json!({"snapshot":self.runtime.snapshot(),"status":status,"environments":environments,"insights":insights}),
        )
    }

    fn refactors(&self, request: &HttpRequest) -> Result<serde_json::Value, RuntimeError> {
        self.runtime.suggest_refactors(
            &scope(request, 1),
            request.query("language").filter(|value| !value.is_empty()),
            number(request, "min_score", 760)?,
            number(request, "limit", 8)?,
            0,
            0,
        )
    }

    fn change_plan(&self, request: &HttpRequest) -> Result<serde_json::Value, RuntimeError> {
        self.runtime.scan_risks(
            &self.risk_baseline,
            &self.root,
            number(request, "limit", 20)?,
        )
    }

    fn architecture(&self, request: &HttpRequest) -> Result<serde_json::Value, RuntimeError> {
        self.runtime.get_architecture(
            &scope(request, 4),
            number(request, "package_depth", 2)?,
            number(request, "limit", 50)?,
            number(request, "offset", 0)?,
        )
    }

    fn snippet(&self, request: &HttpRequest) -> Result<serde_json::Value, RuntimeError> {
        self.runtime
            .get_code_snippet(required(request, "symbol")?, optional_path(request)?)
    }

    fn refresh(&mut self) -> Result<(), String> {
        match self.runtime.refresh(&self.root) {
            Ok(_) => Ok(()),
            Err(error) if error.code() == "revision_changed" => {
                Runtime::index_committed_head(&self.root, &self.state)
                    .map_err(|error| error.to_string())?;
                self.runtime = Runtime::open(&self.state).map_err(|error| error.to_string())?;
                self.risk_baseline = self.runtime.risk_baseline();
                self.runtime
                    .refresh(&self.root)
                    .map_err(|error| error.to_string())?;
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

fn required<'a>(request: &'a HttpRequest, name: &str) -> Result<&'a str, RuntimeError> {
    request
        .query(name)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            RuntimeError::public(
                "cgrx.invalid_arguments",
                format!("query parameter {name} is required"),
            )
        })
}

fn optional_path(request: &HttpRequest) -> Result<Option<&str>, RuntimeError> {
    let Some(value) = request.query("path") else {
        return Ok(None);
    };
    if value.trim().is_empty()
        || value.contains('\0')
        || Path::new(value).is_absolute()
        || Path::new(value).components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(RuntimeError::public(
            "cgrx.invalid_path",
            "path must be a non-empty repository-relative path without parent traversal",
        ));
    }
    Ok(Some(value))
}

fn number<T>(request: &HttpRequest, name: &str, default: T) -> Result<T, RuntimeError>
where
    T: std::str::FromStr,
{
    request.query(name).map_or(Ok(default), |value| {
        value.parse().map_err(|_| {
            RuntimeError::public(
                "cgrx.invalid_arguments",
                format!("query parameter {name} is invalid"),
            )
        })
    })
}

fn scope(request: &HttpRequest, max_depth: u8) -> Scope {
    let include = request
        .query("scope")
        .filter(|value| !value.trim().is_empty())
        .map_or_else(
            || vec!["**".to_owned()],
            |value| value.split(',').map(str::to_owned).collect(),
        );
    Scope {
        include,
        exclude: Vec::new(),
        relation_kinds: vec![RelationKind::Calls, RelationKind::Implements],
        max_depth,
    }
}

fn capability_token() -> Result<String, String> {
    let mut bytes = [0_u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|error| format!("secure random source unavailable: {error}"))?;
    let mut token = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(&mut token, "{byte:02x}").expect("writing to String cannot fail");
    }
    Ok(token)
}

fn open_browser(url: &str) -> Result<(), String> {
    let executable = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(executable)
        .arg(url)
        .spawn()
        .map_err(|error| format!("failed to open browser with {executable}: {error}"))?;
    Ok(())
}

fn static_response(path: &str) -> Option<HttpResponse> {
    Some(match path {
        "/" | "/index.html" => HttpResponse::html(assets::INDEX),
        "/assets/styles.css" => HttpResponse::css(assets::STYLES),
        "/assets/topology-worker.js" => HttpResponse::javascript(assets::TOPOLOGY_WORKER),
        "/assets/layout-worker.js" => HttpResponse::javascript(assets::LAYOUT_WORKER),
        "/assets/app.js" => HttpResponse::javascript(assets::APP),
        _ => return None,
    })
}
