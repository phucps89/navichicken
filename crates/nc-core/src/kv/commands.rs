//! How the safety gate and a Redis driver's own read-only check judge a
//! console command (spec §10).

use crate::error::{NcError, codes};
use crate::sql::{DangerReason, StatementKind};

/// What the static command table says about a console command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Classified {
    Kind(StatementKind),
    /// The console never sends this command; `command` is its upper-case
    /// name (with the subcommand for `CLIENT REPLY`).
    Refused {
        command: String,
    },
    /// Not a Redis 7.2 core command (a module command, a typo, an empty
    /// line). The caller asks the server (`COMMAND INFO`, see
    /// [`kind_from_flags`]) or treats it as a write.
    NotInTable,
}

/// Commands with the `write` flag in Redis 7.2, plus the admin commands that
/// change the server (`SHUTDOWN SAVE BGSAVE BGREWRITEAOF REPLICAOF SLAVEOF
/// FAILOVER SWAPDB`). Commands decided by their arguments or subcommand
/// (`SORT`, `GEORADIUS`, `EVAL`, `CONFIG`, …) and `FLUSHDB`/`FLUSHALL` are
/// not listed: [`classify_command`] handles them first.
pub const WRITE_COMMANDS: &[&str] = &[
    "APPEND",
    "BGREWRITEAOF",
    "BGSAVE",
    "BITFIELD",
    "BITOP",
    "BLMOVE",
    "BLMPOP",
    "BLPOP",
    "BRPOP",
    "BRPOPLPUSH",
    "BZMPOP",
    "BZPOPMAX",
    "BZPOPMIN",
    "COPY",
    "DECR",
    "DECRBY",
    "DEL",
    "EXPIRE",
    "EXPIREAT",
    "FAILOVER",
    "GEOADD",
    "GEOSEARCHSTORE",
    "GETDEL",
    "GETEX",
    "GETSET",
    "HDEL",
    "HINCRBY",
    "HINCRBYFLOAT",
    "HMSET",
    "HSET",
    "HSETNX",
    "INCR",
    "INCRBY",
    "INCRBYFLOAT",
    "LINSERT",
    "LMOVE",
    "LMPOP",
    "LPOP",
    "LPUSH",
    "LPUSHX",
    "LREM",
    "LSET",
    "LTRIM",
    "MIGRATE",
    "MOVE",
    "MSET",
    "MSETNX",
    "PERSIST",
    "PEXPIRE",
    "PEXPIREAT",
    "PFADD",
    "PFDEBUG",
    "PFMERGE",
    "PSETEX",
    "RENAME",
    "RENAMENX",
    "REPLICAOF",
    "RESTORE",
    "RESTORE-ASKING",
    "RPOP",
    "RPOPLPUSH",
    "RPUSH",
    "RPUSHX",
    "SADD",
    "SAVE",
    "SDIFFSTORE",
    "SET",
    "SETBIT",
    "SETEX",
    "SETNX",
    "SETRANGE",
    "SHUTDOWN",
    "SINTERSTORE",
    "SLAVEOF",
    "SMOVE",
    "SPOP",
    "SREM",
    "SUNIONSTORE",
    "SWAPDB",
    "UNLINK",
    "XACK",
    "XADD",
    "XAUTOCLAIM",
    "XCLAIM",
    "XDEL",
    "XREADGROUP",
    "XSETID",
    "XTRIM",
    "ZADD",
    "ZDIFFSTORE",
    "ZINCRBY",
    "ZINTERSTORE",
    "ZMPOP",
    "ZPOPMAX",
    "ZPOPMIN",
    "ZRANGESTORE",
    "ZREM",
    "ZREMRANGEBYLEX",
    "ZREMRANGEBYRANK",
    "ZREMRANGEBYSCORE",
    "ZUNIONSTORE",
];

/// Every other Redis 7.2 core command without the `write` flag: data reads,
/// the read-only variants (`EVAL_RO`, `SORT_RO`, `GEORADIUS_RO`, …), the
/// server-info commands (`INFO TIME LASTSAVE ROLE DBSIZE WAIT LOLWUT …`),
/// `PUBLISH`, and the connection and transaction commands (`MULTI EXEC
/// DISCARD WATCH UNWATCH SELECT PING ECHO`: each queued command is judged
/// when it is sent).
pub const READ_COMMANDS: &[&str] = &[
    "ASKING",
    "BITCOUNT",
    "BITFIELD_RO",
    "BITPOS",
    "DBSIZE",
    "DISCARD",
    "DUMP",
    "ECHO",
    "EVALSHA_RO",
    "EVAL_RO",
    "EXEC",
    "EXISTS",
    "EXPIRETIME",
    "FCALL_RO",
    "GEODIST",
    "GEOHASH",
    "GEOPOS",
    "GEORADIUSBYMEMBER_RO",
    "GEORADIUS_RO",
    "GEOSEARCH",
    "GET",
    "GETBIT",
    "GETRANGE",
    "HEXISTS",
    "HGET",
    "HGETALL",
    "HKEYS",
    "HLEN",
    "HMGET",
    "HRANDFIELD",
    "HSCAN",
    "HSTRLEN",
    "HVALS",
    "INFO",
    "LASTSAVE",
    "LCS",
    "LINDEX",
    "LLEN",
    "LOLWUT",
    "LPOS",
    "LRANGE",
    "MGET",
    "MULTI",
    "PEXPIRETIME",
    "PFCOUNT",
    "PFSELFTEST",
    "PING",
    "PTTL",
    "PUBLISH",
    "RANDOMKEY",
    "READONLY",
    "READWRITE",
    "ROLE",
    "SCAN",
    "SCARD",
    "SDIFF",
    "SELECT",
    "SINTER",
    "SINTERCARD",
    "SISMEMBER",
    "SMEMBERS",
    "SMISMEMBER",
    "SORT_RO",
    "SPUBLISH",
    "SRANDMEMBER",
    "SSCAN",
    "STRLEN",
    "SUBSTR",
    "SUNION",
    "TIME",
    "TOUCH",
    "TTL",
    "TYPE",
    "UNWATCH",
    "WAIT",
    "WAITAOF",
    "WATCH",
    "XLEN",
    "XPENDING",
    "XRANGE",
    "XREAD",
    "XREVRANGE",
    "ZCARD",
    "ZCOUNT",
    "ZDIFF",
    "ZINTER",
    "ZINTERCARD",
    "ZLEXCOUNT",
    "ZMSCORE",
    "ZRANDMEMBER",
    "ZRANGE",
    "ZRANGEBYLEX",
    "ZRANGEBYSCORE",
    "ZRANK",
    "ZREVRANGE",
    "ZREVRANGEBYLEX",
    "ZREVRANGEBYSCORE",
    "ZREVRANK",
    "ZSCAN",
    "ZSCORE",
    "ZUNION",
];

/// Commands the console never sends: they would subscribe or stream
/// (`SUBSCRIBE…`, `MONITOR`, replication), end or reset the connection, switch
/// its identity outside the saved connection and put credentials in history
/// (`AUTH`, `HELLO`), or block a large server (`KEYS`, spec §15: the key
/// browser scans instead). `CLIENT REPLY` is refused too.
const REFUSED_COMMANDS: &[&str] = &[
    "SUBSCRIBE",
    "PSUBSCRIBE",
    "SSUBSCRIBE",
    "UNSUBSCRIBE",
    "PUNSUBSCRIBE",
    "SUNSUBSCRIBE",
    "MONITOR",
    "SYNC",
    "PSYNC",
    "REPLCONF",
    "QUIT",
    "RESET",
    "HELLO",
    "AUTH",
    "KEYS",
];

/// How a container command's subcommand decides its kind.
enum Subcommands {
    /// Every subcommand reads (also none).
    AllRead,
    /// Every subcommand writes.
    AllWrite,
    /// These subcommands read; any other (or none) writes.
    Reads(&'static [&'static str]),
}

const CONTAINERS: &[(&str, Subcommands)] = &[
    ("CONFIG", Subcommands::Reads(&["GET", "HELP"])),
    (
        "CLIENT",
        Subcommands::Reads(&["LIST", "INFO", "GETNAME", "ID", "HELP"]),
    ),
    ("SCRIPT", Subcommands::Reads(&["EXISTS", "HELP"])),
    (
        "FUNCTION",
        Subcommands::Reads(&["LIST", "DUMP", "STATS", "HELP"]),
    ),
    (
        "ACL",
        Subcommands::Reads(&["WHOAMI", "LIST", "USERS", "CAT", "GETUSER", "LOG", "HELP"]),
    ),
    (
        "CLUSTER",
        Subcommands::Reads(&[
            "INFO",
            "NODES",
            "SHARDS",
            "SLOTS",
            "KEYSLOT",
            "COUNTKEYSINSLOT",
            "GETKEYSINSLOT",
            "MYID",
            "HELP",
        ]),
    ),
    (
        "LATENCY",
        Subcommands::Reads(&["DOCTOR", "HISTORY", "LATEST", "GRAPH", "HISTOGRAM", "HELP"]),
    ),
    ("SLOWLOG", Subcommands::Reads(&["GET", "LEN", "HELP"])),
    ("XINFO", Subcommands::AllRead),
    ("OBJECT", Subcommands::AllRead),
    ("MEMORY", Subcommands::AllRead),
    ("COMMAND", Subcommands::AllRead),
    ("PUBSUB", Subcommands::AllRead),
    ("XGROUP", Subcommands::AllWrite),
    ("MODULE", Subcommands::AllWrite),
    ("DEBUG", Subcommands::AllWrite),
];

/// How the safety gate treats `argv` run in database `db` of the connection
/// named `connection_name` (spec §10). Command names and subcommands match
/// in any case; arguments are bytes, so a non-UTF-8 name is
/// [`Classified::NotInTable`].
///
/// - The commands the console never sends (`SUBSCRIBE`…, `MONITOR`,
///   replication, `QUIT`, `RESET`, `AUTH`, `HELLO`, `KEYS`) and `CLIENT
///   REPLY`: [`Classified::Refused`].
/// - `FLUSHDB`: dangerous ([`DangerReason::FlushDb`] of `db`); `FLUSHALL`:
///   dangerous ([`DangerReason::FlushAll`] named `connection_name`).
/// - `SORT` with `STORE`, `GEORADIUS`/`GEORADIUSBYMEMBER` with
///   `STORE`/`STOREDIST` (anywhere after the key: an option value spelled
///   like the keyword errs towards a write), and `EVAL`/`EVALSHA`/`FCALL`:
///   writes; otherwise those reads.
/// - Container commands by subcommand (`CONFIG GET` reads, `CONFIG SET`
///   writes, `ACL LOG RESET` writes, …).
/// - Then [`WRITE_COMMANDS`] and [`READ_COMMANDS`]; anything else is
///   [`Classified::NotInTable`].
///
/// `DEL`/`UNLINK` are plain writes here: only the key browser's
/// [`crate::kv::KvOp::Delete`] counts as dangerous.
///
/// `db` is the database the command will run in: inside a `MULTI`, a queued
/// `SELECT n` moves the commands queued after it to `n`, so callers pass the
/// database that queued `SELECT` names, not the one the session is in now.
pub fn classify_command(argv: &[Vec<u8>], db: u32, connection_name: &str) -> Classified {
    let Some((name, args)) = argv.split_first() else {
        return Classified::NotInTable;
    };
    let is = |arg: &[u8], word: &str| arg.eq_ignore_ascii_case(word.as_bytes());
    let any_arg = |from: usize, words: &[&str]| {
        args.iter()
            .skip(from)
            .any(|a| words.iter().any(|w| is(a, w)))
    };
    let lookup = |table: &[&'static str]| table.iter().copied().find(|n| is(name, n));
    let read = Classified::Kind(StatementKind::Read);
    let write = Classified::Kind(StatementKind::Write);

    if let Some(command) = lookup(REFUSED_COMMANDS) {
        return Classified::Refused {
            command: command.into(),
        };
    }
    let sub = args.first();
    if is(name, "CLIENT") && sub.is_some_and(|s| is(s, "REPLY")) {
        return Classified::Refused {
            command: "CLIENT REPLY".into(),
        };
    }
    if is(name, "FLUSHDB") {
        return Classified::Kind(StatementKind::Dangerous(DangerReason::FlushDb { db }));
    }
    if is(name, "FLUSHALL") {
        return Classified::Kind(StatementKind::Dangerous(DangerReason::FlushAll {
            name: connection_name.into(),
        }));
    }
    if is(name, "EVAL") || is(name, "EVALSHA") || is(name, "FCALL") {
        return write;
    }
    // The first argument is the key.
    if is(name, "SORT") {
        return if any_arg(1, &["STORE"]) { write } else { read };
    }
    if is(name, "GEORADIUS") || is(name, "GEORADIUSBYMEMBER") {
        return if any_arg(1, &["STORE", "STOREDIST"]) {
            write
        } else {
            read
        };
    }
    if is(name, "ACL") && sub.is_some_and(|s| is(s, "LOG")) && any_arg(1, &["RESET"]) {
        return write;
    }
    if let Some((_, rule)) = CONTAINERS.iter().find(|(n, _)| is(name, n)) {
        let reads = match rule {
            Subcommands::AllRead => true,
            Subcommands::AllWrite => false,
            Subcommands::Reads(subs) => sub.is_some_and(|s| subs.iter().any(|w| is(s, w))),
        };
        return if reads { read } else { write };
    }
    if lookup(WRITE_COMMANDS).is_some() {
        write
    } else if lookup(READ_COMMANDS).is_some() {
        read
    } else {
        Classified::NotInTable
    }
}

/// A `SELECT` index as Redis reads it: `0` or a digit 1-9 followed by
/// digits (no sign, no leading zero, no spaces), within `u32`. Anything else
/// Redis rejects when the `SELECT` runs.
pub fn parse_db_index(arg: &[u8]) -> Option<u32> {
    match arg {
        [b'0'] => Some(0),
        [b'1'..=b'9', rest @ ..] if rest.iter().all(u8::is_ascii_digit) => {
            std::str::from_utf8(arg).ok()?.parse().ok()
        }
        _ => None,
    }
}

/// The error for a [`Classified::Refused`] command: `redis.command_refused`
/// with `params.command` (the upper-case name, e.g. `MONITOR`).
pub fn command_refused(command: &str) -> NcError {
    NcError::new(codes::REDIS_COMMAND_REFUSED).with_param("command", command)
}

/// The kind of a command from its `COMMAND INFO` flags (for module commands
/// outside the table): `readonly` without `write` reads, anything else
/// (no flags at all included) writes.
pub fn kind_from_flags(flags: &[String]) -> StatementKind {
    let has = |flag: &str| flags.iter().any(|f| f.eq_ignore_ascii_case(flag));
    if has("readonly") && !has("write") {
        StatementKind::Read
    } else {
        StatementKind::Write
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::cmdline::parse_command_line;

    fn classify(line: &str) -> Classified {
        classify_command(&parse_command_line(line).unwrap(), 0, "c")
    }

    fn kind(line: &str) -> StatementKind {
        match classify(line) {
            Classified::Kind(k) => k,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn classify_read_only_bypass_attempts() {
        let w = |l: &str| {
            matches!(classify_command(&parse_command_line(l).unwrap(), 0, "c"),
                                 Classified::Kind(k) if k.is_write())
        };
        for l in [
            "set k v",
            "SeT k v",
            "eval \"return 1\" 0",
            "EVALSHA abc 0",
            "FCALL f 0",
            "sort k store d",
            "GEORADIUS g 0 0 1 km STORE d",
            "config set maxmemory 1",
            "SCRIPT LOAD x",
            "xgroup create s g $",
            "client kill id 1",
            "FLUSHDB",
            "flushall",
        ] {
            assert!(w(l), "{l} must be a write");
        }
        for l in [
            "get k",
            "sort k",
            "eval_ro \"return 1\" 0",
            "CONFIG GET maxmemory",
            "MULTI",
            "EXEC",
            "scan 0",
            "INFO",
            "info keyspace",
            "TIME",
            "ROLE",
        ] {
            assert!(!w(l), "{l} must be a read");
        }
        assert!(matches!(
            classify_command(&parse_command_line("JSON.SET k $ 1").unwrap(), 0, "c"),
            Classified::NotInTable
        ));
        for l in ["monitor", "keys *", "KEYS user:*"] {
            assert!(
                matches!(
                    classify_command(&parse_command_line(l).unwrap(), 0, "c"),
                    Classified::Refused { .. }
                ),
                "{l}"
            );
        }
    }

    #[test]
    fn classify_more_bypass_attempts_are_writes() {
        // Each queued command of a transaction is judged on its own.
        assert_eq!(kind("multi"), StatementKind::Read);
        assert_eq!(kind("set k v"), StatementKind::Write);
        assert_eq!(kind("exec"), StatementKind::Read);
        for l in [
            "\"SET\" k v",
            "'sEt' k v",
            "\"\\x53ET\" k v",
            "EvAl \"redis.call('set','k','v')\" 0",
            "evalsha_ro_not_really abc 0",
            "fcall_rw f 0",
            "Sort k BY w_* GET # STORE d",
            "sort k limit 0 1 sToRe d",
            "georadius g 0 0 1 km storedist d",
            "GEORADIUSBYMEMBER g m 1 km STORE d",
            "georadiusbymember g m 1 km StoreDist d",
            "CONFIG SET maxmemory 1",
            "config rewrite",
            "config resetstat",
            "script flush",
            "script kill",
            "function load x",
            "function delete lib",
            "acl setuser bob on",
            "acl log reset",
            "cluster reset",
            "slowlog reset",
            "latency reset",
            "module load /x.so",
            "debug sleep 0",
            "bitfield k set u8 0 1",
            "xreadgroup group g c streams s >",
            "swapdb 0 1",
            "shutdown nosave",
            "replicaof no one",
            "JSON.SET k $ 1",
            "",
        ] {
            let argv = parse_command_line(l).unwrap();
            let is_write = match classify_command(&argv, 0, "c") {
                Classified::Kind(k) => k.is_write(),
                // Unknown commands count as writes (spec §10).
                Classified::NotInTable => true,
                Classified::Refused { .. } => true,
            };
            assert!(is_write, "{l} must not be a read");
        }
    }

    #[test]
    fn classify_server_info_commands_are_reads() {
        for l in [
            "INFO",
            "time",
            "LASTSAVE",
            "role",
            "DBSIZE",
            "wait 1 0",
            "LOLWUT",
            "PUBLISH ch m",
            "ping",
            "echo x",
            "select 3",
            "watch k",
            "unwatch",
            "discard",
            "touch k",
            "pfcount h",
            "spublish ch m",
            "waitaof 0 0 0",
        ] {
            assert_eq!(kind(l), StatementKind::Read, "{l}");
        }
    }

    #[test]
    fn classify_admin_writes() {
        for l in [
            "SHUTDOWN",
            "save",
            "BGSAVE",
            "bgrewriteaof",
            "REPLICAOF h 1",
            "slaveof no one",
            "FAILOVER",
            "SWAPDB 0 1",
        ] {
            assert_eq!(kind(l), StatementKind::Write, "{l}");
        }
    }

    #[test]
    fn classify_argument_dependent_commands() {
        let cases = [
            ("sort k", StatementKind::Read),
            ("sort k by store", StatementKind::Write), // over-cautious, never under
            ("sort k store d", StatementKind::Write),
            ("sort_ro k", StatementKind::Read),
            ("georadius g 0 0 1 km withdist", StatementKind::Read),
            ("georadius g 0 0 1 km store d", StatementKind::Write),
            ("georadiusbymember g m 1 km", StatementKind::Read),
            (
                "georadiusbymember g m 1 km storedist d",
                StatementKind::Write,
            ),
            ("georadius_ro g 0 0 1 km", StatementKind::Read),
            ("georadiusbymember_ro g m 1 km", StatementKind::Read),
            ("eval x 0", StatementKind::Write),
            ("evalsha x 0", StatementKind::Write),
            ("fcall f 0", StatementKind::Write),
            ("eval_ro x 0", StatementKind::Read),
            ("evalsha_ro x 0", StatementKind::Read),
            ("fcall_ro f 0", StatementKind::Read),
        ];
        for (line, want) in cases {
            assert_eq!(kind(line), want, "{line}");
        }
    }

    #[test]
    fn classify_container_subcommands() {
        let reads = [
            "config get maxmemory",
            "config help",
            "client list",
            "CLIENT INFO",
            "client getname",
            "client id",
            "script exists abc",
            "function list",
            "function dump",
            "function stats",
            "acl whoami",
            "acl list",
            "acl users",
            "acl cat",
            "acl getuser bob",
            "acl log",
            "acl log 10",
            "cluster info",
            "cluster nodes",
            "cluster shards",
            "cluster slots",
            "cluster keyslot k",
            "cluster countkeysinslot 1",
            "cluster getkeysinslot 1 10",
            "cluster myid",
            "xinfo stream s",
            "object encoding k",
            "memory usage k",
            "command",
            "command info get",
            "latency doctor",
            "latency history event",
            "latency latest",
            "latency graph event",
            "slowlog get 10",
            "slowlog len",
            "pubsub channels",
        ];
        for l in reads {
            assert_eq!(kind(l), StatementKind::Read, "{l}");
        }
        let writes = [
            "config set a b",
            "config",
            "client setname x",
            "client pause 10",
            "client no-evict on",
            "script load x",
            "function restore x",
            "acl deluser bob",
            "acl save",
            "cluster addslots 1",
            "cluster failover",
            "slowlog reset",
            "latency reset",
            "xgroup destroy s g",
            "xgroup help",
            "module list",
            "debug object k",
        ];
        for l in writes {
            assert_eq!(kind(l), StatementKind::Write, "{l}");
        }
    }

    #[test]
    fn classify_refused_commands() {
        for (line, command) in [
            ("subscribe ch", "SUBSCRIBE"),
            ("psubscribe c*", "PSUBSCRIBE"),
            ("ssubscribe ch", "SSUBSCRIBE"),
            ("unsubscribe", "UNSUBSCRIBE"),
            ("punsubscribe", "PUNSUBSCRIBE"),
            ("sunsubscribe", "SUNSUBSCRIBE"),
            ("MoNiToR", "MONITOR"),
            ("sync", "SYNC"),
            ("psync ? -1", "PSYNC"),
            ("replconf listening-port 1", "REPLCONF"),
            ("quit", "QUIT"),
            ("reset", "RESET"),
            ("hello 3 auth u p", "HELLO"),
            ("auth secret", "AUTH"),
            ("keys *", "KEYS"),
            ("client reply off", "CLIENT REPLY"),
            ("CLIENT Reply on", "CLIENT REPLY"),
        ] {
            assert_eq!(
                classify(line),
                Classified::Refused {
                    command: command.into()
                },
                "{line}"
            );
        }
    }

    #[test]
    fn classify_flush_reasons() {
        let argv = parse_command_line("FLUSHDB").unwrap();
        assert_eq!(
            classify_command(&argv, 3, "prod-cache"),
            Classified::Kind(StatementKind::Dangerous(DangerReason::FlushDb { db: 3 }))
        );
        let argv = parse_command_line("flushdb async").unwrap();
        assert_eq!(
            classify_command(&argv, 0, "c"),
            Classified::Kind(StatementKind::Dangerous(DangerReason::FlushDb { db: 0 }))
        );
        let argv = parse_command_line("FLUSHALL ASYNC").unwrap();
        assert_eq!(
            classify_command(&argv, 5, "c"),
            Classified::Kind(StatementKind::Dangerous(DangerReason::FlushAll {
                name: "c".into()
            }))
        );
    }

    #[test]
    fn classify_del_unlink_is_plain_write() {
        for l in ["DEL a b", "unlink a"] {
            assert_eq!(classify(l), Classified::Kind(StatementKind::Write), "{l}");
        }
    }

    #[test]
    fn classify_empty_and_unknown_names() {
        assert_eq!(classify_command(&[], 0, "c"), Classified::NotInTable);
        assert_eq!(
            classify_command(&[b"\xffGET".to_vec()], 0, "c"),
            Classified::NotInTable
        );
        assert_eq!(classify("FT.SEARCH idx *"), Classified::NotInTable);
        assert_eq!(classify("sentinel masters"), Classified::NotInTable);
    }

    #[test]
    fn command_tables_are_upper_case_and_disjoint() {
        let special = [
            "FLUSHDB",
            "FLUSHALL",
            "SORT",
            "GEORADIUS",
            "GEORADIUSBYMEMBER",
            "EVAL",
            "EVALSHA",
            "FCALL",
            "CONFIG",
            "CLIENT",
            "SCRIPT",
            "FUNCTION",
            "ACL",
            "CLUSTER",
            "LATENCY",
            "SLOWLOG",
            "XINFO",
            "OBJECT",
            "MEMORY",
            "COMMAND",
            "PUBSUB",
            "XGROUP",
            "MODULE",
            "DEBUG",
            "KEYS",
            "MONITOR",
            "AUTH",
            "HELLO",
        ];
        assert!(WRITE_COMMANDS.len() > 90, "{}", WRITE_COMMANDS.len());
        assert!(READ_COMMANDS.len() > 90, "{}", READ_COMMANDS.len());
        for name in WRITE_COMMANDS.iter().chain(READ_COMMANDS) {
            assert_eq!(*name, name.to_ascii_uppercase());
            assert!(!special.contains(name), "{name} is decided elsewhere");
            let in_write = WRITE_COMMANDS.iter().filter(|n| *n == name).count();
            let in_read = READ_COMMANDS.iter().filter(|n| *n == name).count();
            assert_eq!(
                in_write + in_read,
                1,
                "{name} listed {in_write}+{in_read} times"
            );
        }
        // Every listed command classifies as its table says, in any case.
        for name in WRITE_COMMANDS {
            assert_eq!(
                kind(&name.to_ascii_lowercase()),
                StatementKind::Write,
                "{name}"
            );
        }
        for name in READ_COMMANDS {
            assert_eq!(
                kind(&name.to_ascii_lowercase()),
                StatementKind::Read,
                "{name}"
            );
        }
    }

    #[test]
    fn kind_from_flags_defaults_to_write() {
        let flags = |f: &[&str]| f.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            kind_from_flags(&flags(&["readonly", "fast"])),
            StatementKind::Read
        );
        assert_eq!(kind_from_flags(&flags(&["READONLY"])), StatementKind::Read);
        assert_eq!(
            kind_from_flags(&flags(&["readonly", "write"])),
            StatementKind::Write
        );
        assert_eq!(
            kind_from_flags(&flags(&["write", "denyoom"])),
            StatementKind::Write
        );
        assert_eq!(kind_from_flags(&flags(&["fast"])), StatementKind::Write);
        assert_eq!(kind_from_flags(&[]), StatementKind::Write);
    }

    #[test]
    fn db_index_follows_redis_grammar() {
        assert_eq!(parse_db_index(b"0"), Some(0));
        assert_eq!(parse_db_index(b"9"), Some(9));
        assert_eq!(parse_db_index(b"15"), Some(15));
        assert_eq!(parse_db_index(b"4294967295"), Some(u32::MAX));
        for bad in [
            &b""[..],
            b"01",
            b"00",
            b"+1",
            b"-1",
            b" 1",
            b"1 ",
            b"1.0",
            b"x",
            b"4294967296",
            b"\xff",
        ] {
            assert_eq!(parse_db_index(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn command_refused_names_the_command() {
        let Classified::Refused { command } = classify("client reply off") else {
            panic!("CLIENT REPLY is refused");
        };
        let e = command_refused(&command);
        assert_eq!(e.code, codes::REDIS_COMMAND_REFUSED);
        assert_eq!(e.params["command"], "CLIENT REPLY");
        assert_eq!(e.detail, None);
    }
}
