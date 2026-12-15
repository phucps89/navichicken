//! The Redis console (spec §15): command lines typed by the user, each run
//! once on a connection the console owns, so stopping a console never
//! touches the key browser.
//!
//! * **Judging a command** ([`Classifier`]): nc-core's command table, then
//!   the server's `COMMAND INFO` flags for a command outside it (asked once
//!   per connection and cached); a refused command fails with
//!   `redis.command_refused`. On a read-only connection the console refuses
//!   whatever is not a read (`safety.read_only_blocked`), queued commands
//!   inside `MULTI` included.
//! * **Session state**: `SELECT` (when it worked), `MULTI` / `EXEC` /
//!   `DISCARD`, and inside `MULTI` the database a queued `SELECT` moves the
//!   later queued commands to ([`KvConsole::db`] is where the next command
//!   runs). Inside `MULTI` a `SELECT` is queued only when it will work at
//!   `EXEC`: a malformed index is refused (`redis.command_refused`), one past
//!   the server's `databases` (asked once when the console opens) fails with
//!   `db.unknown_database`, and neither is sent. When `databases` cannot be
//!   read (`CONFIG` denied), a queued `SELECT` still moves the database, but
//!   a dangerous command queued after it is refused
//!   (`redis.select_unverified`). A cluster console refuses `SELECT`, `MULTI`, `EXEC`, `DISCARD`,
//!   `WATCH` and `UNWATCH`: its commands go to whichever node owns their
//!   keys, so it cannot hold a transaction.
//! * **Replies**: a server error reply is `Ok(KvReply::Error)`; bulk strings
//!   go through [`KvItem::from_prefix`]; arrays, sets and maps keep
//!   [`CONSOLE_MAX_ELEMENTS`] items, then [`KvReply::Omitted`].
//! * **Secrets**: Redis quotes arguments in some error replies (`ERR unknown
//!   command 'x', with args beginning with: …`, `ACL SETUSER` rules). Every
//!   error text the console returns has the arguments nc-core's redaction
//!   masks in that command line ([`Secrets`]) masked as well.
//! * **Lost or stopped connection**: `session.connection_lost`, then every
//!   later call fails the same way. A console never re-dials and never sends
//!   a command twice; in a cluster only a read the server refused without
//!   running it (`MOVED`, `TRYAGAIN`…) is sent again, never a write (one that
//!   fans out to several nodes could run twice on the nodes that took it).

use std::collections::HashMap;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use async_trait::async_trait;
use nc_core::kv::{
    CONSOLE_MAX_ELEMENTS, Classified, KvConsole, KvItem, KvReply, classify_command,
    command_refused, kind_from_flags, parse_command_line, parse_db_index,
};
use nc_core::{NcError, NcResult, QueryCanceller, StatementKind, codes, redact_sql};
use redis::aio::{ConnectionLike, MultiplexedConnection};
use redis::cluster_async::ClusterConnection;
use redis::{ErrorKind, RedisError, Value};
use tokio::sync::Notify;
use tokio::task::AbortHandle;

use crate::connect::{Asker, Live, cluster_retry};
use crate::errors::map_err;

/// Commands that keep state on one server connection; a cluster console
/// refuses them.
const CONNECTION_STATE_COMMANDS: [&str; 6] =
    ["SELECT", "MULTI", "EXEC", "DISCARD", "WATCH", "UNWATCH"];

/// What a masked secret becomes in an error text.
const MASK: &str = "***";

// ---------------------------------------------------------------- judging

/// How a connection and its consoles judge a command: nc-core's table, then
/// the server's `COMMAND INFO` flags for a command outside it.
pub(crate) struct Classifier {
    /// The connection's name (`FLUSHALL` names it).
    name: String,
    asker: Asker,
    /// `COMMAND INFO` answers by lower-case command name.
    kinds: StdMutex<HashMap<Vec<u8>, StatementKind>>,
}

impl Classifier {
    pub(crate) fn new(name: String, asker: Asker) -> Self {
        Self {
            name,
            asker,
            kinds: StdMutex::default(),
        }
    }

    /// `argv` run in database `db`. Fails only with `redis.command_refused`.
    pub(crate) async fn classify(&self, db: u32, argv: &[Vec<u8>]) -> NcResult<StatementKind> {
        match classify_command(argv, db, &self.name) {
            Classified::Kind(kind) => Ok(kind),
            Classified::Refused { command } => Err(command_refused(&command)),
            Classified::NotInTable => Ok(self.server_kind(argv.first()).await),
        }
    }

    /// A command outside the table, by its `COMMAND INFO` flags: a read only
    /// when the server says `readonly` (and not `write`). A command the
    /// server does not know, an empty line, or a `COMMAND INFO` that fails
    /// (not cached then) is a write.
    async fn server_kind(&self, name: Option<&Vec<u8>>) -> StatementKind {
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            return StatementKind::Write;
        };
        let key = name.to_ascii_lowercase();
        if let Some(kind) = self.cache().get(&key) {
            return kind.clone();
        }
        let mut cmd = redis::cmd("COMMAND");
        cmd.arg("INFO").arg(name.as_slice());
        match self.asker.read::<Value>(&cmd).await {
            Ok(reply) => {
                let kind = kind_from_flags(&command_flags(reply));
                self.cache().insert(key, kind.clone());
                kind
            }
            Err(_) => StatementKind::Write,
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<Vec<u8>, StatementKind>> {
        self.kinds.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The flags of the command a `COMMAND INFO <name>` reply describes: the
/// third field of its one entry (none when the entry is nil, i.e. the
/// server does not know the command).
fn command_flags(reply: Value) -> Vec<String> {
    let Value::Array(entries) = reply else {
        return Vec::new();
    };
    let Some(Value::Array(fields)) = entries.into_iter().next() else {
        return Vec::new();
    };
    let Some(Value::Array(flags)) = fields.into_iter().nth(2) else {
        return Vec::new();
    };
    flags
        .into_iter()
        .filter_map(|f| match f {
            Value::SimpleString(s) => Some(s),
            Value::BulkString(b) => Some(String::from_utf8_lossy(&b).into_owned()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------- secrets

/// The arguments of one command line that nc-core's redaction masks (`AUTH`,
/// `HELLO … AUTH`, `MIGRATE … AUTH`, `ACL SETUSER` password rules, `CONFIG
/// SET requirepass`, a URI's password…), as text, so they can be masked in
/// an error text that quotes them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Secrets(Vec<String>);

impl Secrets {
    /// Runs `argv`, written as a redis-cli line, through
    /// [`nc_core::redact_sql`] and keeps the arguments it changed. When it
    /// replaced several arguments with one mask (`AUTH user pass`), every
    /// argument from the first changed one on counts; when the masked line
    /// cannot be read back, every argument but the command name does.
    pub(crate) fn of(argv: &[Vec<u8>]) -> Self {
        let line = argv
            .iter()
            .map(|a| cli_token(a))
            .collect::<Vec<_>>()
            .join(" ");
        let redacted = redact_sql(&line);
        if redacted == line {
            return Self::default();
        }
        let masked: Vec<usize> = match parse_command_line(&redacted) {
            Ok(r) if r.len() == argv.len() => {
                (0..argv.len()).filter(|&i| r[i] != argv[i]).collect()
            }
            Ok(r) => {
                let first = (0..argv.len())
                    .find(|&i| r.get(i) != Some(&argv[i]))
                    .unwrap_or(argv.len());
                (first..argv.len()).collect()
            }
            Err(_) => (1..argv.len()).collect(),
        };
        Self(
            masked
                .into_iter()
                .map(|i| String::from_utf8_lossy(&argv[i]).into_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        )
    }

    fn extend(&mut self, other: Secrets) {
        self.0.extend(other.0);
    }

    /// `text` with every secret replaced by `***`. Redis cuts the arguments
    /// it quotes short (`with args beginning with: 's3cr'`), so a quoted
    /// piece that a secret starts with is masked as well.
    pub(crate) fn mask(&self, text: &str) -> String {
        if self.0.is_empty() {
            return text.to_owned();
        }
        let mut secrets: Vec<&str> = self.0.iter().map(String::as_str).collect();
        // A secret that contains another is masked whole.
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        let mut out = text.to_owned();
        for s in &secrets {
            out = out.replace(s, MASK);
        }
        let parts: Vec<&str> = out.split('\'').collect();
        let last = parts.len() - 1;
        parts
            .iter()
            .enumerate()
            .map(|(i, part)| {
                let quoted = i % 2 == 1 && i < last;
                if quoted && !part.is_empty() && secrets.iter().any(|s| s.starts_with(part)) {
                    MASK
                } else {
                    part
                }
            })
            .collect::<Vec<_>>()
            .join("'")
    }

    fn mask_error(&self, mut e: NcError) -> NcError {
        if self.0.is_empty() {
            return e;
        }
        e.detail = e.detail.map(|d| self.mask(&d));
        for v in e.params.values_mut() {
            *v = self.mask(v);
        }
        e
    }

    fn mask_reply(&self, reply: &mut KvReply) {
        if self.0.is_empty() {
            return;
        }
        match reply {
            KvReply::Error(text) => *text = self.mask(text),
            KvReply::Array(items) | KvReply::Set(items) => {
                items.iter_mut().for_each(|r| self.mask_reply(r));
            }
            KvReply::Map(pairs) => {
                for (k, v) in pairs {
                    self.mask_reply(k);
                    self.mask_reply(v);
                }
            }
            _ => {}
        }
    }
}

/// `arg` as redis-cli would read it back: bare when it is plain printable
/// ASCII (so the redaction rules see `AUTH`, `CONFIG SET`… as typed),
/// otherwise double-quoted with `\"`, `\\` and `\xHH` escapes.
fn cli_token(arg: &[u8]) -> String {
    let bare = !arg.is_empty()
        && arg
            .iter()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\'' | b'\\'));
    if bare {
        return String::from_utf8_lossy(arg).into_owned();
    }
    let mut out = String::from("\"");
    for &b in arg {
        match b {
            b'"' | b'\\' => {
                out.push('\\');
                out.push(b as char);
            }
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------- replies

/// A reply as the console shows it (see the module docs).
fn to_reply(v: Value) -> KvReply {
    match v {
        Value::Nil => KvReply::Nil,
        Value::Int(i) => KvReply::Int(i),
        Value::BulkString(bytes) => bulk(bytes),
        Value::SimpleString(s) => KvReply::Simple(s),
        Value::Okay => KvReply::Simple("OK".into()),
        Value::Array(items) => KvReply::Array(capped(items)),
        Value::Set(items) => KvReply::Set(capped(items)),
        Value::Push { data, .. } => KvReply::Array(capped(data)),
        Value::Map(pairs) => {
            let total = pairs.len();
            let mut out: Vec<(KvReply, KvReply)> = pairs
                .into_iter()
                .take(CONSOLE_MAX_ELEMENTS)
                .map(|(k, v)| (to_reply(k), to_reply(v)))
                .collect();
            if let Some(count) = omitted(total) {
                out.push((KvReply::Omitted { count }, KvReply::Nil));
            }
            KvReply::Map(out)
        }
        Value::Attribute { data, .. } => to_reply(*data),
        Value::Double(f) => KvReply::Double(f.to_string()),
        Value::Boolean(b) => KvReply::Bool(b),
        Value::VerbatimString { text, .. } => bulk(text.into_bytes()),
        Value::ServerError(e) => KvReply::Error(match e.details() {
            Some(details) => format!("{} {details}", e.code()),
            None => e.code().to_owned(),
        }),
        // A big number (RESP3 only; the console speaks RESP2).
        other => KvReply::Simple(format!("{other:?}")),
    }
}

fn bulk(bytes: Vec<u8>) -> KvReply {
    let len = bytes.len() as u64;
    KvReply::Bulk(KvItem::from_prefix(bytes, len))
}

fn capped(items: Vec<Value>) -> Vec<KvReply> {
    let total = items.len();
    let mut out: Vec<KvReply> = items
        .into_iter()
        .take(CONSOLE_MAX_ELEMENTS)
        .map(to_reply)
        .collect();
    if let Some(count) = omitted(total) {
        out.push(KvReply::Omitted { count });
    }
    out
}

fn omitted(total: usize) -> Option<u64> {
    (total > CONSOLE_MAX_ELEMENTS).then(|| (total - CONSOLE_MAX_ELEMENTS) as u64)
}

// ---------------------------------------------------------------- console

/// A console's own connection, as opened by the connection.
pub(crate) enum ConsoleConn {
    Standalone(Live),
    Cluster(ClusterConnection),
}

#[derive(Clone)]
enum Sender {
    Standalone(MultiplexedConnection),
    Cluster(ClusterConnection),
}

/// The console's connection, shared with its stopper.
struct Link {
    closed: AtomicBool,
    stop: Notify,
    /// Taken away on close: dropping the last cluster connection handle
    /// aborts redis-rs's cluster task and closes its node connections.
    sender: StdMutex<Option<Sender>>,
    /// The standalone connection's driver task (aborting it closes the
    /// socket, and a pending command fails).
    task: Option<AbortHandle>,
}

impl Link {
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(sender);
        if let Some(task) = &self.task {
            task.abort();
        }
        self.stop.notify_waiters();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
            || self.task.as_ref().is_some_and(AbortHandle::is_finished)
    }

    fn sender(&self) -> Option<Sender> {
        self.sender
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct Stopper(Arc<Link>);

#[async_trait]
impl QueryCanceller for Stopper {
    async fn cancel(&self) -> NcResult<()> {
        self.0.close();
        Ok(())
    }
}

/// An open `MULTI`.
struct Multi {
    /// Where the next queued command will run (moved by a queued `SELECT`).
    db: u32,
    /// A `SELECT` was queued that could not be checked against the server's
    /// database count, so `db` may be wrong.
    unverified: bool,
    /// Per queued command: the database of a queued `SELECT`.
    selects: Vec<Option<u32>>,
    /// The secrets of the queued commands: `EXEC` answers their errors.
    secrets: Secrets,
}

pub(crate) struct RedisConsole {
    link: Arc<Link>,
    cluster: bool,
    read_only: bool,
    classifier: Arc<Classifier>,
    /// The server's `databases` (`None`: not readable, or a cluster).
    databases: Option<u32>,
    /// The session's database.
    db: u32,
    multi: Option<Multi>,
}

fn lost() -> NcError {
    NcError::new(codes::SESSION_CONNECTION_LOST)
}

/// A lost connection while a command was out: it may or may not have run.
fn lost_during_send() -> NcError {
    lost().with_param("outcome", "unknown")
}

/// The database `SELECT <index>` names, as Redis reads the index.
fn select_target(argv: &[Vec<u8>]) -> Option<u32> {
    parse_db_index(argv.get(1)?)
}

/// `CONFIG GET databases` on a console's own connection; `None` when it is
/// denied (ACL, renamed command) or fails.
async fn database_count(conn: &mut MultiplexedConnection) -> Option<u32> {
    let mut cmd = redis::cmd("CONFIG");
    cmd.arg("GET").arg("databases");
    let pair: Vec<String> = cmd.query_async(conn).await.ok()?;
    pair.get(1)?.parse().ok().filter(|n| *n > 0)
}

impl RedisConsole {
    /// A console on `conn`, in database `db`. A standalone console first
    /// asks the server's database count.
    pub(crate) async fn open(
        mut conn: ConsoleConn,
        db: u32,
        read_only: bool,
        classifier: Arc<Classifier>,
    ) -> Self {
        let databases = match &mut conn {
            ConsoleConn::Standalone(live) => database_count(&mut live.conn).await,
            ConsoleConn::Cluster(_) => None,
        };
        let (sender, task, cluster) = match conn {
            ConsoleConn::Standalone(live) => {
                (Sender::Standalone(live.conn), Some(live.task), false)
            }
            ConsoleConn::Cluster(conn) => (Sender::Cluster(conn), None, true),
        };
        Self {
            link: Arc::new(Link {
                closed: AtomicBool::new(false),
                stop: Notify::new(),
                sender: StdMutex::new(Some(sender)),
                task,
            }),
            cluster,
            read_only,
            classifier,
            databases,
            db,
            multi: None,
        }
    }

    /// Inside `MULTI`: refuses a `SELECT` that would fail at `EXEC`, and a
    /// dangerous command queued after a `SELECT` that could not be checked.
    fn check_queued(&self, name: &str, argv: &[Vec<u8>], kind: &StatementKind) -> NcResult<()> {
        let Some(multi) = &self.multi else {
            return Ok(());
        };
        if name == "SELECT" && argv.len() == 2 {
            return match select_target(argv) {
                None => Err(command_refused("SELECT").with_param("reason", "invalid_index")),
                Some(i) if self.databases.is_some_and(|n| i >= n) => {
                    Err(NcError::new(codes::DB_UNKNOWN_DATABASE).with_param("db", i))
                }
                Some(_) => Ok(()),
            };
        }
        if multi.unverified && matches!(kind, StatementKind::Dangerous(_)) {
            return Err(NcError::new(codes::REDIS_SELECT_UNVERIFIED).with_param("command", name));
        }
        Ok(())
    }

    /// Sends `cmd` once (see the module docs for the cluster read retry).
    /// An error reply comes back as `Value::ServerError`. A lost connection,
    /// a timeout or any other failure on the wire closes the console; a
    /// cluster node without a connection (nothing was sent) does not.
    async fn send(&self, cmd: &redis::Cmd, read: bool) -> NcResult<Value> {
        let mut stopped = pin!(self.link.stop.notified());
        // Registered before the check, so a stop in between still wakes us.
        stopped.as_mut().enable();
        if self.link.is_closed() {
            return Err(lost());
        }
        let Some(sender) = self.link.sender() else {
            return Err(lost());
        };
        // The raw reply: an error inside an array (`EXEC`) stays a value.
        let call = async move {
            match sender {
                Sender::Standalone(mut conn) => conn.req_packed_command(cmd).await,
                Sender::Cluster(conn) => {
                    cluster_retry(read, false, || {
                        let mut conn = conn.clone();
                        async move {
                            match conn.req_packed_command(cmd).await {
                                // So that a refusal that ran nothing is seen.
                                Ok(Value::ServerError(e)) => Err(e.into()),
                                res => res,
                            }
                        }
                    })
                    .await
                }
            }
        };
        let res = tokio::select! {
            res = call => res,
            () = stopped => return Err(lost_during_send()),
        };
        let e = match res {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        if let Some(reply) = error_reply(&e) {
            return Ok(reply);
        }
        if e.kind() == ErrorKind::ClusterConnectionNotFound && !self.link.is_closed() {
            return Err(map_err(&e));
        }
        let mapped = map_err(&e);
        let was_closed = self.link.is_closed();
        self.link.close();
        Err(
            if was_closed || mapped.code == codes::SESSION_CONNECTION_LOST {
                lost_during_send()
            } else {
                mapped
            },
        )
    }

    /// Follows what the command `name` did to the session (`reply` is its
    /// answer); returns the secrets of the queued commands on `EXEC`.
    fn track(&mut self, name: &str, argv: &[Vec<u8>], reply: &Value, secrets: &Secrets) -> Secrets {
        let failed = matches!(reply, Value::ServerError(_));
        let Some(multi) = &mut self.multi else {
            match name {
                "MULTI" if !failed => {
                    self.multi = Some(Multi {
                        db: self.db,
                        unverified: false,
                        selects: Vec::new(),
                        secrets: Secrets::default(),
                    });
                }
                "SELECT" if !failed => {
                    if let Some(db) = select_target(argv) {
                        self.db = db;
                    }
                }
                _ => {}
            }
            return Secrets::default();
        };
        match name {
            // EXEC ends the transaction whatever it answers (an array, nil
            // after a failed WATCH, EXECABORT).
            "EXEC" => {
                let multi = self.multi.take().expect("in MULTI");
                if let Value::Array(replies) = reply {
                    for (select, r) in multi.selects.iter().zip(replies) {
                        if let Some(db) = select
                            && !matches!(r, Value::ServerError(_))
                        {
                            self.db = *db;
                        }
                    }
                }
                return multi.secrets;
            }
            "DISCARD" if !failed => self.multi = None,
            _ if matches!(reply, Value::SimpleString(s) if s == "QUEUED") => {
                let select = (name == "SELECT").then(|| select_target(argv)).flatten();
                if let Some(db) = select {
                    multi.db = db;
                    multi.unverified |= self.databases.is_none();
                }
                multi.selects.push(select);
                multi.secrets.extend(secrets.clone());
            }
            _ => {}
        }
        Secrets::default()
    }
}

/// The error reply inside a failed call, as a value.
fn error_reply(e: &RedisError) -> Option<Value> {
    let errors = e.clone().into_server_errors()?;
    errors
        .first()
        .map(|(_, err)| Value::ServerError(err.clone()))
}

impl Drop for RedisConsole {
    fn drop(&mut self) {
        self.link.close();
    }
}

#[async_trait]
impl KvConsole for RedisConsole {
    async fn run(&mut self, argv: &[Vec<u8>]) -> NcResult<KvReply> {
        if self.link.is_closed() {
            return Err(lost());
        }
        let kind = self.classifier.classify(self.db(), argv).await?;
        let name = argv
            .first()
            .map(|n| String::from_utf8_lossy(n).to_ascii_uppercase())
            .unwrap_or_default();
        if self.cluster && CONNECTION_STATE_COMMANDS.contains(&name.as_str()) {
            return Err(command_refused(&name));
        }
        if self.read_only && kind.is_write() {
            return Err(NcError::new(codes::SAFETY_READ_ONLY_BLOCKED));
        }
        if argv.is_empty() {
            return Ok(KvReply::Error("ERR empty command".into()));
        }
        self.check_queued(&name, argv, &kind)?;
        let mut secrets = Secrets::of(argv);
        let mut cmd = redis::Cmd::new();
        for arg in argv {
            cmd.arg(arg.as_slice());
        }
        let value = self
            .send(&cmd, kind == StatementKind::Read)
            .await
            .map_err(|e| secrets.mask_error(e))?;
        let queued = self.track(&name, argv, &value, &secrets);
        secrets.extend(queued);
        let mut reply = to_reply(value);
        secrets.mask_reply(&mut reply);
        Ok(reply)
    }

    fn db(&self) -> u32 {
        self.multi.as_ref().map_or(self.db, |m| m.db)
    }

    fn in_multi(&self) -> bool {
        self.multi.is_some()
    }

    /// Outside `MULTI` a `PING` checks the connection; inside it (where a
    /// `PING` would be queued) only what is known without sending.
    async fn is_alive(&mut self) -> bool {
        if self.multi.is_none() && !self.link.is_closed() {
            let _ = self.send(&redis::cmd("PING"), true).await;
        }
        !self.link.is_closed()
    }

    fn stopper(&self) -> Arc<dyn QueryCanceller> {
        Arc::new(Stopper(self.link.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(line: &str) -> Vec<Vec<u8>> {
        parse_command_line(line).unwrap()
    }

    fn secrets(line: &str) -> Vec<String> {
        Secrets::of(&argv(line)).0
    }

    #[test]
    fn secrets_are_what_the_redaction_masks() {
        assert_eq!(secrets("AUTH s3cret"), ["s3cret"]);
        assert_eq!(secrets("auth alice s3cret"), ["alice", "s3cret"]);
        assert_eq!(
            secrets("HELLO 3 AUTH default s3cret SETNAME x"),
            ["default", "s3cret", "SETNAME", "x"]
        );
        assert_eq!(
            secrets("CONFIG SET requirepass p1 maxmemory 10mb masterauth p2"),
            ["p1", "p2"]
        );
        assert_eq!(
            secrets("ACL SETUSER u on >pw1 <pw2 ~* +@all"),
            [">pw1", "<pw2"]
        );
        assert_eq!(
            secrets("MIGRATE h 6379 k 0 1000 AUTH2 user pw"),
            ["user", "pw"]
        );
        // Quoted and binary arguments are read back as redis-cli would.
        assert_eq!(secrets("CONFIG SET requirepass \"a b'c\""), ["a b'c"]);
        assert_eq!(
            Secrets::of(&[b"AUTH".to_vec(), b"\xff\x00x".to_vec()]).0,
            [String::from_utf8_lossy(b"\xff\x00x").into_owned()]
        );
        // A URI's password masks the whole argument.
        assert_eq!(secrets("SET k redis://u:pw@host"), ["redis://u:pw@host"]);
        // Nothing to mask.
        assert!(secrets("SET k v").is_empty());
        assert!(secrets("CONFIG SET maxmemory 1").is_empty());
        assert!(secrets("ACL SETUSER u on ~* +@all").is_empty());
        assert!(Secrets::of(&[]).0.is_empty());
    }

    #[test]
    fn error_texts_lose_their_secrets() {
        let s = Secrets::of(&argv("ACL SETUSER u <s3cret-pass"));
        let tail = "The password you are trying to remove from the user does not exist";
        assert_eq!(
            s.mask(&format!(
                "ERR Error in ACL SETUSER modifier '<s3cret-pass': {tail}"
            )),
            format!("ERR Error in ACL SETUSER modifier '***': {tail}")
        );
        // A quoted argument Redis cut short.
        let s = Secrets::of(&argv("CONFIG SET requirepass abcdefghij"));
        assert_eq!(
            s.mask("ERR unknown command 'X', with args beginning with: 'requirepass' 'abcd' "),
            "ERR unknown command 'X', with args beginning with: 'requirepass' '***' "
        );
        // The longer secret first; text without secrets stays.
        let s = Secrets(vec!["ab".into(), "abcd".into()]);
        assert_eq!(s.mask("x abcd y ab"), "x *** y ***");
        assert_eq!(Secrets::default().mask("ERR 'abc'"), "ERR 'abc'");
        assert_eq!(s.mask("unbalanced 'ab"), "unbalanced '***");
        // Errors: detail and params.
        let e = NcError::new(codes::DB_SERVER_ERROR)
            .with_param("prefix", "ab")
            .with_detail("ERR 'abcd'");
        let e = s.mask_error(e);
        assert_eq!(e.detail.as_deref(), Some("ERR '***'"));
        assert_eq!(e.params["prefix"], "***");
        // Replies: every error text, nested ones included.
        let mut reply = KvReply::Array(vec![
            KvReply::Error("ERR abcd".into()),
            KvReply::Simple("abcd".into()),
            KvReply::Map(vec![(KvReply::Nil, KvReply::Error("x ab".into()))]),
        ]);
        s.mask_reply(&mut reply);
        assert_eq!(
            reply,
            KvReply::Array(vec![
                KvReply::Error("ERR ***".into()),
                KvReply::Simple("abcd".into()),
                KvReply::Map(vec![(KvReply::Nil, KvReply::Error("x ***".into()))]),
            ])
        );
    }

    #[test]
    fn cli_tokens_read_back_as_the_argument() {
        for arg in [
            &b"plain"[..],
            b"",
            b"two words",
            b"q\"uote",
            b"it's",
            b"back\\slash",
            b"\x00\xff\n",
            "é".as_bytes(),
        ] {
            assert_eq!(
                parse_command_line(&cli_token(arg)).unwrap(),
                vec![arg.to_vec()],
                "{arg:?}"
            );
        }
        assert_eq!(cli_token(b"AUTH"), "AUTH");
    }

    fn fixture(name: &str) -> Value {
        let bytes = match name {
            "get" => &include_bytes!("../tests/fixtures/redis72_command_info_get.resp")[..],
            "set" => include_bytes!("../tests/fixtures/redis72_command_info_set.resp"),
            _ => include_bytes!("../tests/fixtures/redis72_command_info_nosuchcmd.resp"),
        };
        redis::parse_redis_value(bytes).unwrap()
    }

    #[test]
    fn command_info_flags() {
        assert_eq!(command_flags(fixture("get")), ["readonly", "fast"]);
        assert_eq!(
            kind_from_flags(&command_flags(fixture("get"))),
            StatementKind::Read
        );
        let set = command_flags(fixture("set"));
        assert!(set.contains(&"write".to_owned()), "{set:?}");
        assert_eq!(kind_from_flags(&set), StatementKind::Write);
        assert!(command_flags(fixture("nosuchcmd")).is_empty());
        assert!(command_flags(Value::Nil).is_empty());
    }

    #[test]
    fn replies_are_capped_and_previewed() {
        let n = CONSOLE_MAX_ELEMENTS + 2;
        let reply = to_reply(Value::Array(vec![Value::Int(1); n]));
        let KvReply::Array(items) = reply else {
            panic!("array");
        };
        assert_eq!(items.len(), CONSOLE_MAX_ELEMENTS + 1);
        assert_eq!(items[CONSOLE_MAX_ELEMENTS], KvReply::Omitted { count: 2 });
        let KvReply::Set(items) = to_reply(Value::Set(vec![Value::Nil; n])) else {
            panic!("set");
        };
        assert_eq!(items.last(), Some(&KvReply::Omitted { count: 2 }));
        let KvReply::Map(pairs) = to_reply(Value::Map(vec![(Value::Int(1), Value::Okay); n]))
        else {
            panic!("map");
        };
        assert_eq!(pairs.len(), CONSOLE_MAX_ELEMENTS + 1);
        assert_eq!(pairs[CONSOLE_MAX_ELEMENTS].0, KvReply::Omitted { count: 2 });
        let KvReply::Bulk(item) = to_reply(Value::BulkString(vec![b'x'; 70_000])) else {
            panic!("bulk");
        };
        assert_eq!((item.bytes.0.len(), item.len), (64 * 1024, 70_000));
        assert_eq!(to_reply(Value::Okay), KvReply::Simple("OK".into()));
        assert_eq!(to_reply(Value::Boolean(true)), KvReply::Bool(true));
        assert_eq!(to_reply(Value::Double(1.5)), KvReply::Double("1.5".into()));
        assert_eq!(
            to_reply(redis::parse_redis_value(b"-ERR boom here\r\n").unwrap()),
            KvReply::Error("ERR boom here".into())
        );
    }
}
