//! S2a.0 — hestia knows its caller (entity-accounts PRD r6, SAGE #834; hestia #954).
//!
//! Over TCP loopback hestia cannot tell one local uid from another: a member proves itself only
//! by the `plugin_id` it asserts, so any local process can connect as any member. A unix-socket
//! listener closes that at the kernel. On accept, the peer's uid is read with `SO_PEERCRED`
//! (tokio's `UnixStream::peer_cred`, `getpeereid` on macOS), carried on every request of that
//! connection inside a [`Transport`] extension, and `hestia_connect` checks the claimed member
//! against the operator's uid map ([`CALLER_UID_MAP_FILE`]). The TCP listener stamps
//! [`Transport::Tcp`], so a connect that arrives with no marker at all is refused rather than
//! read as TCP.
//!
//! HONEST SCOPE of this first slice:
//! - The check binds the CLAIM AT CONNECT. A `session_id` minted over the socket is still a
//!   bearer token afterwards; binding later calls to the minting uid is the next slice.
//! - The TCP listener is unchanged and stays open. Callers move to the socket member by member;
//!   closing TCP to members is a deploy decision once they have.
//! - The uid that runs hestia is the operator's. On Legion today every seat shares that uid
//!   (PRD F3), so a caller at the daemon's uid is reported `peercred:daemon-uid` and NOT narrowed:
//!   the kernel proves the uid, and the uid proves nothing finer. That stays true until seats
//!   have their own uids (S8).

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

/// The kernel's account of who is on the other end of a unix-socket connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerCred {
    pub uid: u32,
    pub gid: u32,
    /// Linux reports it with the uid; on macOS tokio reads it separately (`LOCAL_PEERPID`).
    /// Nothing here decides on it.
    pub pid: Option<i32>,
}

/// Which listener a request arrived on, stamped on the HTTP request by that listener. The
/// connect handler reads it back through rmcp's request parts; a request carrying neither
/// variant is one whose transport is unknown, and `hestia_connect` refuses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// TCP: the caller is named only by the `plugin_id` it asserts.
    Tcp,
    /// Unix socket: the caller is the uid the kernel reported at accept.
    Unix(CallerCred),
}

/// Stamp [`Transport::Tcp`] on every request `app` serves that carries no marker yet. For the
/// TCP listener only. It never overwrites, so a socket request keeps its credential even if this
/// layer ends up on the app the socket serves.
pub fn mark_tcp(app: axum::Router) -> axum::Router {
    app.layer(axum::middleware::from_fn(
        |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
            if req.extensions().get::<Transport>().is_none() {
                req.extensions_mut().insert(Transport::Tcp);
            }
            next.run(req).await
        },
    ))
}

/// Operator-written map, `<home>/caller-uids.json`: `{"uids": {"1001": "legion-being"}}`.
/// Each value is the member id (`plugin_id`) that uid may connect as. A uid maps to ONE member.
pub const CALLER_UID_MAP_FILE: &str = "caller-uids.json";

#[derive(Debug, Default, Deserialize)]
struct UidMapFile {
    #[serde(default)]
    uids: BTreeMap<String, String>,
}

/// The map exists but someone other than the daemon's uid could have written or replaced it, so
/// it is not read. Carried through `anyhow` so [`check_claim`] can name it apart from a map that
/// merely fails to parse.
#[derive(Debug)]
pub struct UidMapUnsafe {
    pub path: std::path::PathBuf,
    pub reason: String,
}

impl std::fmt::Display for UidMapUnsafe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.path.display(), self.reason)
    }
}

impl std::error::Error for UidMapUnsafe {}

/// Open the map for reading only if no uid but the daemon's (or root, for the directory) can
/// write or replace it — the rule OpenSSH's StrictModes applies to `authorized_keys`, for the
/// same reason: the file says who a uid may be. The home directory is checked first, then the
/// file: owned by the daemon's effective uid, a regular file and not a symlink, no group or
/// other write bit. The file is checked on the open handle, so what is read is what was checked.
/// Directories above the home are not checked; where the home lives is the installer's to secure.
#[cfg(unix)]
fn open_uid_map_strict(home: &Path, path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    // SAFETY: geteuid(2) cannot fail and touches no memory.
    let euid = unsafe { libc::geteuid() };
    let refuse = |p: &Path, reason: String| -> anyhow::Error {
        UidMapUnsafe { path: p.to_path_buf(), reason }.into()
    };

    // The map sits directly in the home, so the home is the only directory between them.
    let dir = std::fs::metadata(home).with_context(|| format!("stat {}", home.display()))?;
    if !dir.is_dir() {
        return Err(refuse(home, "is not a directory".into()));
    }
    if dir.uid() != euid && dir.uid() != 0 {
        return Err(refuse(
            home,
            format!("is owned by uid {}, not the daemon's uid {euid} or root", dir.uid()),
        ));
    }
    if dir.mode() & 0o022 != 0 {
        return Err(refuse(
            home,
            format!("is group- or other-writable (mode {:04o})", dir.mode() & 0o7777),
        ));
    }

    let link = std::fs::symlink_metadata(path).with_context(|| format!("stat {}", path.display()))?;
    if link.file_type().is_symlink() {
        return Err(refuse(path, "is a symlink".into()));
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let meta = file.metadata().with_context(|| format!("stat {}", path.display()))?;
    if !meta.is_file() {
        return Err(refuse(path, "is not a regular file".into()));
    }
    if meta.uid() != euid {
        return Err(refuse(
            path,
            format!("is owned by uid {}, not the daemon's uid {euid}", meta.uid()),
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(refuse(
            path,
            format!("is group- or other-writable (mode {:04o})", meta.mode() & 0o7777),
        ));
    }
    Ok(file)
}

/// Read fresh on every connect, so an operator edit takes effect without a restart. A map that
/// is present but unreadable, malformed, or (on unix) writable or replaceable by another uid
/// fails CLOSED: every socket caller other than the daemon's own uid is refused, with the reason
/// named.
pub fn load_uid_map(home: &Path) -> Result<BTreeMap<u32, String>> {
    use std::io::Read;
    let path = home.join(CALLER_UID_MAP_FILE);
    // `symlink_metadata`, not `exists`: a dangling symlink at the path is present, and refused.
    if matches!(std::fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(BTreeMap::new());
    }
    #[cfg(unix)]
    let mut file = open_uid_map_strict(home, &path)?;
    #[cfg(not(unix))]
    let mut file = std::fs::File::open(&path).with_context(|| format!("opening {}", path.display()))?;
    let mut raw = String::new();
    file.read_to_string(&mut raw).with_context(|| format!("reading {}", path.display()))?;
    let file: UidMapFile =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    let mut out = BTreeMap::new();
    for (k, v) in file.uids {
        let uid: u32 = k
            .parse()
            .with_context(|| format!("{}: uid key {k:?} is not a number", path.display()))?;
        if v.is_empty() {
            anyhow::bail!("{}: uid {uid} maps to an empty member id", path.display());
        }
        out.insert(uid, v);
    }
    Ok(out)
}

#[cfg(unix)]
pub fn daemon_uid() -> u32 {
    // SAFETY: getuid(2) cannot fail and touches no memory.
    unsafe { libc::getuid() }
}

/// No unix listener exists off unix, so no `CallerCred` is ever present and this is never compared.
#[cfg(not(unix))]
pub fn daemon_uid() -> u32 {
    u32::MAX
}

/// The outcome of checking a connect claim against the caller's kernel uid.
#[derive(Debug, PartialEq, Eq)]
pub enum ClaimCheck {
    /// No `CallerCred`: the call came over TCP ([`Transport::Tcp`]). Nothing is proven beyond
    /// the assertion.
    Asserted,
    /// The uid is mapped to exactly this member.
    PeercredMapped { uid: u32 },
    /// The caller runs as the daemon's own uid and that uid is not mapped: proven uid, unnarrowed.
    PeercredDaemonUid { uid: u32 },
    Refused { code: &'static str, message: String, detail: Value },
}

impl ClaimCheck {
    pub fn caller_json(&self) -> Option<Value> {
        match self {
            ClaimCheck::Asserted => Some(json!({ "basis": "asserted" })),
            ClaimCheck::PeercredMapped { uid } => Some(json!({ "basis": "peercred", "uid": uid })),
            ClaimCheck::PeercredDaemonUid { uid } => {
                Some(json!({ "basis": "peercred:daemon-uid", "uid": uid }))
            }
            ClaimCheck::Refused { .. } => None,
        }
    }
}

/// Decide whether `cred` may connect as `plugin_id`, given the operator's map and the daemon uid.
pub fn check_claim(
    cred: Option<CallerCred>,
    plugin_id: &str,
    map: &Result<BTreeMap<u32, String>>,
    daemon_uid: u32,
) -> ClaimCheck {
    let Some(cred) = cred else { return ClaimCheck::Asserted };
    let map = match map {
        Ok(m) => m,
        Err(e) if cred.uid == daemon_uid => {
            // The operator's own uid is never locked out by its own broken map file; it is the
            // uid that has to fix it. Still unnarrowed, still reported.
            tracing::warn!("caller uid map unreadable, daemon-uid caller admitted: {e:#}");
            return ClaimCheck::PeercredDaemonUid { uid: cred.uid };
        }
        Err(e) if e.downcast_ref::<UidMapUnsafe>().is_some() => {
            return ClaimCheck::Refused {
                code: "hestia.caller.uid_map_unsafe",
                message: format!(
                    "the caller uid map ({CALLER_UID_MAP_FILE}) says which member a uid may \
                     connect as, and a uid other than the daemon's could have written it, so it \
                     is not trusted and no socket caller other than the daemon's own uid can be \
                     identified: {e:#}"
                ),
                detail: json!({ "uid": cred.uid, "plugin_id": plugin_id }),
            }
        }
        Err(e) => {
            return ClaimCheck::Refused {
                code: "hestia.caller.uid_map_unreadable",
                message: format!(
                    "the caller uid map ({CALLER_UID_MAP_FILE}) cannot be read, so no socket \
                     caller other than the daemon's own uid can be identified: {e:#}"
                ),
                detail: json!({ "uid": cred.uid, "plugin_id": plugin_id }),
            }
        }
    };
    match map.get(&cred.uid) {
        Some(member) if member == plugin_id => ClaimCheck::PeercredMapped { uid: cred.uid },
        Some(member) => ClaimCheck::Refused {
            code: "hestia.caller.mismatch",
            message: format!(
                "uid {} may connect only as {member:?}, not {plugin_id:?} (kernel peer \
                 credential checked against {CALLER_UID_MAP_FILE})",
                cred.uid
            ),
            detail: json!({ "uid": cred.uid, "plugin_id": plugin_id, "mapped_member": member }),
        },
        None if cred.uid == daemon_uid => ClaimCheck::PeercredDaemonUid { uid: cred.uid },
        None => ClaimCheck::Refused {
            code: "hestia.caller.unmapped",
            message: format!(
                "uid {} is not in {CALLER_UID_MAP_FILE}; a socket caller at a uid other than the \
                 daemon's must be mapped to the one member it may connect as",
                cred.uid
            ),
            detail: json!({ "uid": cred.uid, "plugin_id": plugin_id }),
        },
    }
}

/// Bind the unix socket at `path`. A stale socket file is removed first; anything else at the
/// path is refused. The socket is created `0666` because the kernel, not the file mode, is what
/// identifies the caller (restrict the parent directory to restrict who may dial at all).
/// Separate from [`serve_bound_unix`] so the daemon learns of a bind or chmod failure before it
/// starts serving, not when the listener task is finally joined.
#[cfg(unix)]
pub fn bind_unix(path: &Path) -> Result<tokio::net::UnixListener> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_socket() {
            std::fs::remove_file(path)
                .with_context(|| format!("removing stale socket {}", path.display()))?;
        } else {
            anyhow::bail!("{} exists and is not a socket; refusing to replace it", path.display());
        }
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("binding unix socket {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))
        .with_context(|| format!("chmod {}", path.display()))?;
    tracing::info!("Hestia MCP server listening on unix:{}", path.display());
    Ok(listener)
}

/// [`bind_unix`] then [`serve_bound_unix`].
#[cfg(unix)]
pub async fn serve_unix(
    app: axum::Router,
    path: std::path::PathBuf,
    shutdown: tokio_util::sync::CancellationToken,
) -> Result<()> {
    let listener = bind_unix(&path)?;
    serve_bound_unix(app, listener, path, shutdown).await
}

/// Serve `app` on a bound unix socket, stamping each connection's peer credential onto every
/// request it carries (as [`Transport::Unix`]). The socket file at `path` is removed on shutdown.
#[cfg(unix)]
pub async fn serve_bound_unix(
    app: axum::Router,
    listener: tokio::net::UnixListener,
    path: std::path::PathBuf,
    shutdown: tokio_util::sync::CancellationToken,
) -> Result<()> {
    use hyper::server::conn::http1::Builder;
    use hyper_util::rt::TokioIo;
    use tower::ServiceExt;

    loop {
        let (stream, _) = tokio::select! {
            _ = shutdown.cancelled() => break,
            r = listener.accept() => match r {
                Ok(s) => s,
                Err(e) => { tracing::warn!("unix accept failed: {e}"); continue; }
            },
        };
        // No credential, no connection: a caller the kernel cannot name is not served here.
        let cred = match stream.peer_cred() {
            Ok(c) => CallerCred { uid: c.uid(), gid: c.gid(), pid: c.pid() },
            Err(e) => {
                tracing::warn!("unix peer credential unavailable, dropping connection: {e}");
                continue;
            }
        };
        let app = app.clone();
        tokio::spawn(async move {
            let svc = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                req.extensions_mut().insert(Transport::Unix(cred));
                app.clone().oneshot(req.map(axum::body::Body::new))
            });
            if let Err(e) = Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!("unix connection ended: {e}");
            }
        });
    }
    let _ = std::fs::remove_file(&path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cred(uid: u32) -> Option<CallerCred> {
        Some(CallerCred { uid, gid: uid, pid: None })
    }
    fn map(pairs: &[(u32, &str)]) -> Result<BTreeMap<u32, String>> {
        Ok(pairs.iter().map(|(u, m)| (*u, m.to_string())).collect())
    }

    #[test]
    fn tcp_caller_is_asserted_only() {
        assert_eq!(check_claim(None, "x", &map(&[]), 1000), ClaimCheck::Asserted);
    }

    #[test]
    fn mapped_uid_connects_only_as_its_member() {
        let m = map(&[(1001, "legion-being")]);
        assert_eq!(
            check_claim(cred(1001), "legion-being", &m, 1000),
            ClaimCheck::PeercredMapped { uid: 1001 }
        );
        match check_claim(cred(1001), "claude-code", &m, 1000) {
            ClaimCheck::Refused { code, .. } => assert_eq!(code, "hestia.caller.mismatch"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unmapped_foreign_uid_is_refused_daemon_uid_is_unnarrowed() {
        let m = map(&[]);
        match check_claim(cred(1002), "anyone", &m, 1000) {
            ClaimCheck::Refused { code, .. } => assert_eq!(code, "hestia.caller.unmapped"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            check_claim(cred(1000), "anyone", &m, 1000),
            ClaimCheck::PeercredDaemonUid { uid: 1000 }
        );
    }

    #[test]
    fn a_mapped_daemon_uid_is_narrowed_like_any_other() {
        let m = map(&[(1000, "claude-code")]);
        match check_claim(cred(1000), "legion-being", &m, 1000) {
            ClaimCheck::Refused { code, .. } => assert_eq!(code, "hestia.caller.mismatch"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn broken_map_fails_closed_except_for_the_operator_uid() {
        let m: Result<BTreeMap<u32, String>> = Err(anyhow::anyhow!("bad json"));
        match check_claim(cred(1002), "x", &m, 1000) {
            ClaimCheck::Refused { code, .. } => assert_eq!(code, "hestia.caller.uid_map_unreadable"),
            other => panic!("{other:?}"),
        }
        assert_eq!(check_claim(cred(1000), "x", &m, 1000), ClaimCheck::PeercredDaemonUid { uid: 1000 });
    }

    /// The listener stamps the kernel's uid on the request: a raw HTTP/1.1 GET over the socket
    /// reaches a handler that reads [`Transport`], and the uid it reads is this process's.
    #[cfg(unix)]
    #[tokio::test]
    async fn unix_listener_stamps_the_peer_uid_on_each_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = std::env::temp_dir().join(format!("hestia-sock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("h.sock");
        let app = axum::Router::new().route(
            "/who",
            axum::routing::get(|axum::Extension(t): axum::Extension<Transport>| async move {
                match t {
                    Transport::Unix(c) => c.uid.to_string(),
                    Transport::Tcp => "tcp".to_string(),
                }
            }),
        );
        let stop = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(serve_unix(app, sock.clone(), stop.clone()));
        let mut stream = None;
        for _ in 0..100 {
            if let Ok(s) = tokio::net::UnixStream::connect(&sock).await {
                stream = Some(s);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let mut s = stream.expect("socket never came up");
        s.write_all(b"GET /who HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut buf = String::new();
        s.read_to_string(&mut buf).await.unwrap();
        assert!(buf.starts_with("HTTP/1.1 200"), "{buf}");
        assert!(buf.ends_with(&daemon_uid().to_string()), "{buf}");
        stop.cancel();
        task.await.unwrap().unwrap();
        assert!(!sock.exists(), "socket file removed on shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_listener_refuses_to_replace_a_non_socket() {
        let dir = std::env::temp_dir().join(format!("hestia-sock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("not-a-socket");
        std::fs::write(&path, b"keep me").unwrap();
        let err = serve_unix(axum::Router::new(), path.clone(), Default::default()).await.unwrap_err();
        assert!(format!("{err:#}").contains("not a socket"), "{err:#}");
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where a test MCP client dials: a fresh connection per request, as the session id (not the
    /// connection) is what carries an MCP session.
    #[cfg(unix)]
    enum Dial {
        Unix(std::path::PathBuf),
        Tcp(std::net::SocketAddr),
    }

    #[cfg(unix)]
    impl Dial {
        /// One JSON-RPC POST to `/mcp`. Returns the response head and its JSON body, if it has one.
        async fn post(&self, session: Option<&str>, body: &Value) -> (String, Option<Value>) {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let body = body.to_string();
            let sid = session.map(|s| format!("mcp-session-id: {s}\r\n")).unwrap_or_default();
            let req = format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                 Accept: application/json, text/event-stream\r\n{sid}Content-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let mut raw = String::new();
            match self {
                Dial::Unix(path) => {
                    let mut s = tokio::net::UnixStream::connect(path).await.unwrap();
                    s.write_all(req.as_bytes()).await.unwrap();
                    s.read_to_string(&mut raw).await.unwrap();
                }
                Dial::Tcp(addr) => {
                    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                    s.write_all(req.as_bytes()).await.unwrap();
                    s.read_to_string(&mut raw).await.unwrap();
                }
            }
            let (head, rest) = raw.split_once("\r\n\r\n").unwrap_or_else(|| panic!("no head: {raw}"));
            assert!(head.starts_with("HTTP/1.1 2"), "{raw}");
            let json = rest
                .find('{')
                .zip(rest.rfind('}'))
                .map(|(a, b)| serde_json::from_str(&rest[a..=b]).unwrap_or_else(|e| panic!("{e}: {raw}")));
            (head.to_string(), json)
        }

        /// A real MCP exchange: initialize, initialized, then one request. Returns its `result`.
        async fn mcp(&self, method: &str, params: Value) -> Value {
            let (head, init) = self
                .post(
                    None,
                    &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                        "protocolVersion": "2024-11-05", "capabilities": {},
                        "clientInfo": {"name": "peer-cred-test", "version": "0"}}}),
                )
                .await;
            assert!(init.is_some_and(|v| v.get("result").is_some()), "initialize failed: {head}");
            let session = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("mcp-session-id").then(|| v.trim().to_string())
                })
                .unwrap_or_else(|| panic!("no mcp-session-id: {head}"));
            self.post(Some(&session), &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await;
            let (_, reply) = self
                .post(
                    Some(&session),
                    &json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": params}),
                )
                .await;
            let reply = reply.unwrap_or_else(|| panic!("{method} returned no body"));
            assert!(reply.get("result").is_some(), "{method}: {reply}");
            reply["result"].clone()
        }

        /// `tools/call`; returns the tool's structured reply.
        async fn tool(&self, name: &str, arguments: Value) -> Value {
            self.mcp("tools/call", json!({"name": name, "arguments": arguments})).await
                ["structuredContent"]
                .clone()
        }

        /// `hestia_connect` as `plugin_id`, with no host session id.
        async fn mcp_connect(&self, plugin_id: &str) -> Value {
            self.tool("hestia_connect", json!({"plugin_id": plugin_id, "host_agent": "peer-cred-test"}))
                .await
        }

        /// `hestia_connect` (or its dry run) as `plugin_id` under a host session id, the reuse key.
        async fn connect_keyed(&self, tool: &str, plugin_id: &str, host_session_id: &str) -> Value {
            self.tool(
                tool,
                json!({"plugin_id": plugin_id, "host_agent": "peer-cred-test",
                       "host_session_id": host_session_id}),
            )
            .await
        }

        /// `resources/read`; returns the resource's JSON body.
        async fn read(&self, uri: &str) -> Value {
            let out = self.mcp("resources/read", json!({"uri": uri})).await;
            let text = out["contents"][0]["text"].as_str().unwrap_or_else(|| panic!("{out}"));
            serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
        }
    }

    /// A daemon state in a fresh `0700` home.
    #[cfg(unix)]
    fn mcp_state() -> (tempfile::TempDir, crate::server::SharedState) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        // A temp dir takes its mode from the umask; the uid map is refused in a writable home.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let vault = crate::vault::Vault::init(dir.path().join("v.enc"), "p".into()).unwrap();
        let state = crate::server::build_state(vault, dir.path(), "p").unwrap();
        (dir, state)
    }

    /// [`mcp_state`] and the `/mcp` app the daemon mounts over it.
    #[cfg(unix)]
    fn mcp_app() -> (tempfile::TempDir, axum::Router) {
        let (dir, state) = mcp_state();
        let app = axum::Router::new().nest_service("/mcp", super::super::http::mcp_service(state));
        (dir, app)
    }

    /// The map that lets this process's uid connect as `member` only.
    #[cfg(unix)]
    fn map_this_uid_to(home: &Path, member: &str) {
        write_map(home, &format!(r#"{{"uids":{{"{}":"{member}"}}}}"#, daemon_uid()), 0o600);
    }

    /// Serve `app` on a socket inside `dir` and wait until it accepts.
    #[cfg(unix)]
    async fn serve_on_socket(
        app: axum::Router,
        dir: &Path,
    ) -> (Dial, tokio_util::sync::CancellationToken, tokio::task::JoinHandle<Result<()>>) {
        let sock = dir.join("h.sock");
        let stop = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(serve_unix(app, sock.clone(), stop.clone()));
        for _ in 0..100 {
            if tokio::net::UnixStream::connect(&sock).await.is_ok() {
                return (Dial::Unix(sock), stop, task);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("socket never came up");
    }

    /// The whole link, end to end: the uid the kernel reports for a socket connection reaches the
    /// `hestia_connect` handler through hyper, axum and rmcp, and the reply says so.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_connect_over_the_unix_socket_is_peercred() {
        let (dir, app) = mcp_app();
        let (dial, stop, task) = serve_on_socket(app, dir.path()).await;
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["caller"]["basis"], "peercred:daemon-uid", "{out}");
        assert_eq!(out["caller"]["uid"], daemon_uid(), "{out}");
        assert!(out["sessionId"].is_string(), "{out}");

        // The operator's map is read on the same path: once this uid is mapped to one member,
        // the socket refuses it as any other.
        map_this_uid_to(dir.path(), "member-a");
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["caller"]["basis"], "peercred", "{out}");
        let out = dial.mcp_connect("member-b").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        assert!(out.get("sessionId").is_none(), "{out}");
        stop.cancel();
        task.await.unwrap().unwrap();
    }

    /// Serve `app` on a loopback TCP port, as given: the caller decides whether it is marked.
    #[cfg(unix)]
    async fn serve_on_tcp(app: axum::Router) -> Dial {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Dial::Tcp(addr)
    }

    /// The TCP listener's marker makes the same journey, and TCP keeps its meaning: asserted.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_connect_over_marked_tcp_is_asserted() {
        let (_dir, app) = mcp_app();
        let dial = serve_on_tcp(mark_tcp(app)).await;
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["caller"], json!({ "basis": "asserted" }), "{out}");
        assert!(out["sessionId"].is_string(), "{out}");
    }

    /// A listener that stamps nothing stands in for a marker lost on the way to the handler:
    /// the connect is refused by name and no session is minted.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_connect_with_no_transport_marker_is_refused() {
        let (_dir, app) = mcp_app();
        let dial = serve_on_tcp(app).await;
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.transport_unknown", "{out}");
        assert!(out.get("sessionId").is_none(), "{out}");
    }

    /// `mark_tcp` on the app the socket serves does not turn a socket caller into a TCP one.
    #[cfg(unix)]
    #[tokio::test]
    async fn mark_tcp_does_not_overwrite_a_socket_credential() {
        let (dir, app) = mcp_app();
        let (dial, stop, task) = serve_on_socket(mark_tcp(app), dir.path()).await;
        let out = dial.mcp_connect("member-a").await;
        assert_eq!(out["caller"]["basis"], "peercred:daemon-uid", "{out}");
        stop.cancel();
        task.await.unwrap().unwrap();
    }

    /// The dry run returns an existing session's real id, so over the socket it takes the
    /// decision connect takes: a uid mapped to one member cannot lift another member's session
    /// through it, while the daemon uid, an admitted uid and TCP get what they got before.
    #[cfg(unix)]
    #[tokio::test]
    async fn dry_run_over_the_unix_socket_takes_the_connect_decision() {
        const DRY: &str = "hestia_connect_dry_run";
        let (dir, app) = mcp_app();
        let (sock, stop, task) = serve_on_socket(app.clone(), dir.path()).await;
        let tcp = serve_on_tcp(mark_tcp(app.clone())).await;
        let unmarked = serve_on_tcp(app).await;

        let b = tcp.connect_keyed("hestia_connect", "member-b", "hs-b").await;
        let sid_b = b["sessionId"].as_str().unwrap_or_else(|| panic!("{b}")).to_string();

        // No map: this uid is the daemon's, unnarrowed, and the dry run answers as it always did.
        let out = sock.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["sessionId"], sid_b.as_str(), "{out}");
        assert_eq!(out["dryRun"], true, "{out}");
        let out = tcp.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["sessionId"], sid_b.as_str(), "{out}");

        // Mapped to member-a: connect as member-b is refused, and so is the dry run for it.
        map_this_uid_to(dir.path(), "member-a");
        let out = sock.connect_keyed("hestia_connect", "member-b", "hs-b").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        let out = sock.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        assert!(!out.to_string().contains(&sid_b), "the refusal must not carry the session: {out}");

        // Its own member's session it may still look up.
        let a = sock.connect_keyed("hestia_connect", "member-a", "hs-a").await;
        assert_eq!(a["caller"]["basis"], "peercred", "{a}");
        let out = sock.connect_keyed(DRY, "member-a", "hs-a").await;
        assert_eq!(out["sessionId"], a["sessionId"], "{out}");

        // TCP is unchanged by the map; a listener that stamps nothing is refused.
        let out = tcp.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["sessionId"], sid_b.as_str(), "{out}");
        let out = unmarked.connect_keyed(DRY, "member-b", "hs-b").await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.transport_unknown", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");

        stop.cancel();
        task.await.unwrap().unwrap();
    }

    /// A uid other than this process's cannot be had in a test, so its credential is constructed
    /// and handed to the dry run where the dispatch would hand it: unmapped it is refused, mapped
    /// to another member it is refused, mapped to this member it gets the session.
    #[cfg(unix)]
    #[tokio::test]
    async fn dry_run_refuses_a_foreign_uid_that_connect_would_refuse() {
        use super::super::handler::{tool_connect, tool_connect_dry_run_as};
        let (dir, state) = mcp_state();
        let args = json!({"plugin_id": "member-b", "host_agent": "t", "host_session_id": "hs-b"});
        let sid_b = tool_connect(&state, &args).await.unwrap()["sessionId"].as_str().unwrap().to_string();
        let foreign = daemon_uid() + 1;
        let as_foreign = Some(Transport::Unix(CallerCred { uid: foreign, gid: foreign, pid: None }));

        let out = tool_connect_dry_run_as(&state, &args, as_foreign).await.unwrap();
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.unmapped", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");

        write_map(dir.path(), &format!(r#"{{"uids":{{"{foreign}":"member-a"}}}}"#), 0o600);
        let out = tool_connect_dry_run_as(&state, &args, as_foreign).await.unwrap();
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");

        write_map(dir.path(), &format!(r#"{{"uids":{{"{foreign}":"member-b"}}}}"#), 0o600);
        let out = tool_connect_dry_run_as(&state, &args, as_foreign).await.unwrap();
        assert_eq!(out["sessionId"], sid_b.as_str(), "{out}");

        let out = tool_connect_dry_run_as(&state, &args, None).await.unwrap();
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.transport_unknown", "{out}");
    }

    /// `hestia://session/own` with no session id named hands over the only connected session.
    /// Over the socket that is given only to a uid that could have connected as its member.
    #[cfg(unix)]
    #[tokio::test]
    async fn session_own_over_the_unix_socket_takes_the_connect_decision() {
        const OWN: &str = "hestia://session/own";
        let (dir, app) = mcp_app();
        let (sock, stop, task) = serve_on_socket(app.clone(), dir.path()).await;
        let tcp = serve_on_tcp(mark_tcp(app.clone())).await;
        let unmarked = serve_on_tcp(app).await;

        let b = tcp.mcp_connect("member-b").await;
        let sid_b = b["sessionId"].as_str().unwrap_or_else(|| panic!("{b}")).to_string();

        // The daemon uid, unmapped, and TCP read it as before.
        assert_eq!(sock.read(OWN).await["session_id"], sid_b.as_str());
        assert_eq!(tcp.read(OWN).await["session_id"], sid_b.as_str());

        map_this_uid_to(dir.path(), "member-a");
        let out = sock.read(OWN).await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.mismatch", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");
        // Naming the session id is presenting it: a caller that already holds it reads it back.
        let out = sock.read(&format!("{OWN}?session_id={sid_b}")).await;
        assert_eq!(out["session_id"], sid_b.as_str(), "{out}");

        map_this_uid_to(dir.path(), "member-b");
        assert_eq!(sock.read(OWN).await["session_id"], sid_b.as_str());

        let out = unmarked.read(OWN).await;
        assert_eq!(out["_hestia_error"]["code"], "hestia.caller.transport_unknown", "{out}");
        assert!(!out.to_string().contains(&sid_b), "{out}");

        stop.cancel();
        task.await.unwrap().unwrap();
    }

    /// A requested socket that cannot be bound fails the serve call at once; TCP is not left
    /// serving with the socket silently absent.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_fails_at_startup_when_the_unix_socket_cannot_be_bound() {
        let (dir, state) = mcp_state();
        let path = dir.path().join("not-a-socket");
        std::fs::write(&path, b"keep me").unwrap();
        let served = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            super::super::serve_with_options(state, "127.0.0.1:0", None, Some(path.clone())),
        )
        .await
        .expect("serve kept running although its unix socket could not be bound");
        let err = served.unwrap_err();
        assert!(format!("{err:#}").contains("not a socket"), "{err:#}");
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
    }

    /// A fresh home directory with exactly `mode`, whatever the umask.
    #[cfg(unix)]
    fn home_with_mode(mode: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hestia-uidmap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        dir
    }

    /// Write the map into `home` with exactly `mode`.
    #[cfg(unix)]
    fn write_map(home: &Path, body: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let path = home.join(CALLER_UID_MAP_FILE);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    const ONE_MEMBER: &str = r#"{"uids":{"1001":"legion-being"}}"#;

    /// The map is refused as unsafe, the refusal names `what`, and a foreign uid — even the one
    /// the map names — gets `uid_map_unsafe` while the daemon's own uid still connects.
    #[cfg(unix)]
    fn assert_unsafe(home: &Path, what: &str) {
        let loaded = load_uid_map(home);
        let err = loaded.as_ref().expect_err("an unsafe map must not load");
        assert!(err.downcast_ref::<UidMapUnsafe>().is_some(), "{err:#}");
        assert!(format!("{err:#}").contains(what), "{err:#}");
        match check_claim(cred(1001), "legion-being", &loaded, 1000) {
            ClaimCheck::Refused { code, message, .. } => {
                assert_eq!(code, "hestia.caller.uid_map_unsafe");
                assert!(message.contains(what), "{message}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            check_claim(cred(1000), "x", &loaded, 1000),
            ClaimCheck::PeercredDaemonUid { uid: 1000 }
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_owner_only_map_in_an_owner_only_home_is_accepted() {
        let home = home_with_mode(0o700);
        write_map(&home, ONE_MEMBER, 0o600);
        assert_eq!(load_uid_map(&home).unwrap().get(&1001).map(String::as_str), Some("legion-being"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn a_group_writable_map_is_refused() {
        let home = home_with_mode(0o700);
        write_map(&home, ONE_MEMBER, 0o660);
        assert_unsafe(&home, "caller-uids.json is group- or other-writable (mode 0660)");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn an_other_writable_map_is_refused() {
        let home = home_with_mode(0o700);
        write_map(&home, ONE_MEMBER, 0o602);
        assert_unsafe(&home, "caller-uids.json is group- or other-writable (mode 0602)");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_map_is_refused_even_to_a_safe_target() {
        let home = home_with_mode(0o700);
        let target = home.join("real.json");
        std::fs::write(&target, ONE_MEMBER).unwrap();
        std::os::unix::fs::symlink(&target, home.join(CALLER_UID_MAP_FILE)).unwrap();
        assert_unsafe(&home, "caller-uids.json is a symlink");
        // A dangling link is still a link, not an absent map.
        std::fs::remove_file(&target).unwrap();
        assert_unsafe(&home, "caller-uids.json is a symlink");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn a_map_in_a_writable_home_is_refused() {
        for mode in [0o770, 0o707] {
            let home = home_with_mode(mode);
            write_map(&home, ONE_MEMBER, 0o600);
            let dir = home.display().to_string();
            assert_unsafe(&home, &format!("{dir} is group- or other-writable (mode {mode:04o})"));
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_map_that_is_not_a_regular_file_is_refused() {
        let home = home_with_mode(0o700);
        std::fs::create_dir(home.join(CALLER_UID_MAP_FILE)).unwrap();
        assert_unsafe(&home, "caller-uids.json is not a regular file");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn map_file_parses_and_rejects_bad_keys() {
        let dir = std::env::temp_dir().join(format!("hestia-uidmap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // The parse is what is under test; pin modes the ownership check accepts under any umask.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert!(load_uid_map(&dir).unwrap().is_empty());
        std::fs::write(dir.join(CALLER_UID_MAP_FILE), r#"{"uids":{"1001":"legion-being"}}"#).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let map = dir.join(CALLER_UID_MAP_FILE);
            std::fs::set_permissions(&map, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(load_uid_map(&dir).unwrap().get(&1001).map(String::as_str), Some("legion-being"));
        std::fs::write(dir.join(CALLER_UID_MAP_FILE), r#"{"uids":{"dp":"x"}}"#).unwrap();
        assert!(load_uid_map(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
