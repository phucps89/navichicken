//! SQL text handling shared by every SQL driver.
//!
//! - [`lexer`]: one-pass tokenizer that knows each flavor's strings, quoted
//!   identifiers, comments and (MySQL) `DELIMITER` directives. Other code that
//!   needs to look at keywords while skipping strings/comments builds on it.
//! - [`split`] / [`statement_at`]: cut a script into statements and pick the
//!   one under the cursor ("run at cursor").
//! - [`utf16_to_byte`] / [`byte_to_utf16`]: offsets crossing IPC are UTF-16
//!   code units (JavaScript), Rust works in UTF-8 bytes.
//! - [`classify`]: what a statement does (read, write, DDL, dangerous), the
//!   input of the production safety gate in [`crate::safety`].
//! - [`LexerMode`]: server settings that move string boundaries (MySQL
//!   `NO_BACKSLASH_ESCAPES` / `ANSI_QUOTES`, Postgres
//!   `standard_conforming_strings`). The `*_with` variants take one; a
//!   script must be split and classified with the mode the server runs it
//!   under, or a statement hidden in what looks like a string can reach it.
//!   [`changes_lexer_mode`] spots statements that change those settings.

mod classify;
pub mod lexer;
mod offset;
mod split;

pub use classify::{
    DangerReason, FromTable, StatementKind, changes_client_charset, changes_lexer_mode,
    changes_lexer_mode_midway, classify, classify_with, may_change_database, single_table_select,
};
pub use lexer::{LexerMode, client_charset_is_ascii_safe};
pub use offset::{byte_to_utf16, utf16_to_byte};
pub use split::{
    ObjectStatements, StatementSpan, split, split_object_statements,
    split_object_statements_checked, split_with, statement_at,
};

/// The SQL grammar family a dialect follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlFlavor {
    MySql,
    Postgres,
}

/// Splitting and classifying under each server lexer mode: a statement
/// hidden behind a backslash or a double quote must be seen exactly when
/// the server sees it.
#[cfg(test)]
mod lexer_mode_tests {
    use super::*;
    use SqlFlavor::{MySql, Postgres};

    const MYSQL_DEFAULT: LexerMode = LexerMode {
        backslash_escapes: true,
        ansi_quotes: false,
    };
    const NO_BACKSLASH_ESCAPES: LexerMode = LexerMode {
        backslash_escapes: false,
        ansi_quotes: false,
    };
    const ANSI_QUOTES: LexerMode = LexerMode {
        backslash_escapes: true,
        ansi_quotes: true,
    };
    const PG_SCS_ON: LexerMode = LexerMode {
        backslash_escapes: false,
        ansi_quotes: false,
    };
    const PG_SCS_OFF: LexerMode = LexerMode {
        backslash_escapes: true,
        ansi_quotes: false,
    };

    fn texts(script: &str, flavor: SqlFlavor, mode: LexerMode) -> Vec<String> {
        split_with(script, flavor, mode)
            .into_iter()
            .map(|s| s.text)
            .collect()
    }

    fn delete_all() -> StatementKind {
        StatementKind::Dangerous(DangerReason::DeleteWithoutWhere { table: "t".into() })
    }

    #[test]
    fn flavor_defaults() {
        assert_eq!(LexerMode::for_flavor(MySql), MYSQL_DEFAULT);
        assert_eq!(LexerMode::for_flavor(Postgres), PG_SCS_ON);
        // The plain functions use the defaults.
        let script = "SELECT '\\'; DELETE FROM t; -- '";
        assert_eq!(
            split(script, MySql),
            split_with(script, MySql, MYSQL_DEFAULT)
        );
        assert_eq!(
            classify(script, MySql),
            classify_with(script, MySql, MYSQL_DEFAULT)
        );
    }

    #[test]
    fn mysql_no_backslash_escapes_exposes_hidden_statement() {
        let script = "SELECT '\\'; DELETE FROM t; -- '";
        // Default mode: one string, one statement.
        assert_eq!(texts(script, MySql, MYSQL_DEFAULT).len(), 1);
        assert_eq!(classify(script, MySql), StatementKind::Read);
        // NO_BACKSLASH_ESCAPES: the string is '\' and DELETE is a statement.
        let t = texts(script, MySql, NO_BACKSLASH_ESCAPES);
        assert_eq!(t, ["SELECT '\\'", "DELETE FROM t"]);
        assert_eq!(
            classify_with(script, MySql, NO_BACKSLASH_ESCAPES),
            delete_all()
        );
        assert_eq!(
            classify_with(&t[1], MySql, NO_BACKSLASH_ESCAPES),
            delete_all()
        );
        // Same for a double-quoted string.
        let dq = "SELECT \"\\\"; DELETE FROM t; -- \"";
        assert_eq!(texts(dq, MySql, MYSQL_DEFAULT).len(), 1);
        assert_eq!(texts(dq, MySql, NO_BACKSLASH_ESCAPES).len(), 2);
    }

    #[test]
    fn mysql_ansi_quotes_exposes_hidden_statement() {
        let script = "SELECT \"\\\"; DELETE FROM t; -- \"";
        assert_eq!(texts(script, MySql, MYSQL_DEFAULT).len(), 1);
        // ANSI_QUOTES: "\" is an identifier; no backslash escape inside.
        let t = texts(script, MySql, ANSI_QUOTES);
        assert_eq!(t, ["SELECT \"\\\"", "DELETE FROM t"]);
        assert_eq!(classify_with(script, MySql, ANSI_QUOTES), delete_all());
        // A doubled quote stays inside the identifier.
        assert_eq!(
            texts("SELECT \"a\"\";b\" FROM t", MySql, ANSI_QUOTES).len(),
            1
        );
    }

    #[test]
    fn pg_standard_conforming_strings_off_exposes_hidden_statement() {
        let script = "SELECT '\\''; DROP TABLE t; --'";
        // scs on: '\' is a string, then `'; DROP TABLE t; --'` is a string.
        assert_eq!(texts(script, Postgres, PG_SCS_ON).len(), 1);
        assert_eq!(classify(script, Postgres), StatementKind::Read);
        // scs off: '\'' is one string holding a quote; DROP is a statement.
        let t = texts(script, Postgres, PG_SCS_OFF);
        assert_eq!(t, ["SELECT '\\''", "DROP TABLE t"]);
        assert_eq!(
            classify_with(script, Postgres, PG_SCS_OFF),
            StatementKind::Dangerous(DangerReason::DropTable { name: "t".into() })
        );
        // E'..' escapes in both modes; B'..', X'..' and U&'..' never do.
        for mode in [PG_SCS_ON, PG_SCS_OFF] {
            assert_eq!(
                texts("SELECT E'\\''; DROP TABLE t; --'", Postgres, mode).len(),
                2
            );
        }
        for lit in ["B'\\'", "X'\\'", "U&'\\'", "u&'\\'", "b'\\'", "x'\\'"] {
            let script = format!("SELECT {lit}; DROP TABLE t; --'");
            assert_eq!(texts(&script, Postgres, PG_SCS_OFF).len(), 2, "{script}");
        }
        // ANSI quotes mean nothing to Postgres: ".." is always an identifier.
        let mode = LexerMode {
            backslash_escapes: false,
            ansi_quotes: true,
        };
        assert_eq!(
            split_with("SELECT \"a;b\"; SELECT 2", Postgres, mode),
            split("SELECT \"a;b\"; SELECT 2", Postgres)
        );
    }

    #[test]
    fn statements_that_change_the_lexer_mode() {
        let m = LexerMode::for_flavor(MySql);
        let p = LexerMode::for_flavor(Postgres);
        for sql in [
            "SET sql_mode = 'NO_BACKSLASH_ESCAPES'",
            "SET SESSION sql_mode = ''",
            "SET LOCAL sql_mode = ''",
            "SET GLOBAL sql_mode = ''",
            "SET @@sql_mode = 'ANSI_QUOTES'",
            "SET @@SESSION.sql_mode := 'ANSI'",
            "set @x = 1, SQL_MODE = 'ANSI'",
            "SET `sql_mode` = ''",
            "/*!40101 SET SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */",
        ] {
            assert!(changes_lexer_mode(sql, MySql, m), "{sql}");
        }
        for sql in [
            "SET standard_conforming_strings = off",
            "SET SESSION standard_conforming_strings TO off",
            "SET LOCAL standard_conforming_strings = off",
            "SET \"standard_conforming_strings\" = off",
            "RESET standard_conforming_strings",
            "RESET ALL",
            "DISCARD ALL",
            "SELECT set_config('standard_conforming_strings', 'off', false)",
            "SELECT \"set_config\"('standard_conforming_strings', 'off', false)",
            "ALTER ROLE app SET standard_conforming_strings = off",
        ] {
            assert!(changes_lexer_mode(sql, Postgres, p), "{sql}");
        }
        for (sql, flavor, mode) in [
            ("SET @x = 1", MySql, m),
            ("SELECT @@sql_mode", MySql, m),
            ("SHOW VARIABLES LIKE 'sql_mode'", MySql, m),
            ("SELECT 'SET sql_mode = 1'", MySql, m),
            ("SET search_path = public", Postgres, p),
            ("SHOW standard_conforming_strings", Postgres, p),
            ("RESET search_path", Postgres, p),
            ("SELECT 1 -- SET sql_mode = ''", MySql, m),
            ("", Postgres, p),
        ] {
            assert!(!changes_lexer_mode(sql, flavor, mode), "{sql}");
        }
    }

    /// One span can carry several server statements (MySQL `DELIMITER`):
    /// a mode change followed by anything inside it is caught too.
    #[test]
    fn lexer_mode_change_inside_one_span() {
        let m = LexerMode::for_flavor(MySql);
        let script = "DELIMITER $$\nSET sql_mode = 'NO_BACKSLASH_ESCAPES'; SELECT '\\'; DELETE FROM t; -- '$$";
        let spans = split_with(script, MySql, m);
        assert_eq!(spans.len(), 1);
        assert!(changes_lexer_mode_midway(&spans[0].text, MySql, m));
        for sql in [
            "/*!40101 SET sql_mode = ''; SELECT 1 */",
            "SET sql_mode = ''; SELECT 1",
        ] {
            assert!(changes_lexer_mode_midway(sql, MySql, m), "{sql}");
        }
        for sql in [
            "SET sql_mode = ''",
            "SET sql_mode = '';",
            "SELECT 1; SET sql_mode = ''",
            "",
        ] {
            assert!(!changes_lexer_mode_midway(sql, MySql, m), "{sql}");
        }
    }

    /// Charset changes and code the classifier cannot see count as lexer
    /// mode changes (fix round 1, findings 1 and 2).
    #[test]
    fn charset_and_dynamic_statements_change_the_lexer_mode() {
        let m = LexerMode::for_flavor(MySql);
        let p = LexerMode::for_flavor(Postgres);
        for sql in [
            "SET NAMES gbk",
            "SET NAMES utf8mb4",
            "set names 'sjis' COLLATE sjis_bin",
            "SET CHARACTER SET gbk",
            "SET CHARSET big5",
            "SET @x = 1, NAMES gbk",
            "SET SESSION character_set_client = gbk",
            "SET @@character_set_connection = gbk",
            "SET @@session.character_set_results = gbk",
            "/*!40101 SET NAMES gbk */",
            "EXECUTE s",
            "execute s USING @a",
            "DO RELEASE_LOCK('x')",
        ] {
            assert!(changes_lexer_mode(sql, MySql, m), "{sql}");
        }
        for sql in [
            "SET client_encoding = 'SJIS'",
            "SET NAMES 'SJIS'",
            "RESET client_encoding",
            "SELECT set_config('client_encoding', 'SJIS', false)",
            "DO $$ BEGIN PERFORM set_config('standard_conforming_strings','off',false); END $$",
            "DO $$ BEGIN PERFORM 1; END $$",
            "SET U&\"standard\\005fconforming_strings\" = off",
            "SELECT U&\"d\\0061ta\" FROM t",
            "EXECUTE q(1)",
        ] {
            assert!(changes_lexer_mode(sql, Postgres, p), "{sql}");
        }
        for (sql, flavor, mode) in [
            ("SELECT @@character_set_client", MySql, m),
            ("SHOW VARIABLES LIKE 'character_set_client'", MySql, m),
            ("SHOW client_encoding", Postgres, p),
            ("SELECT names FROM t", MySql, m),
            ("PREPARE s FROM 'SELECT 1'", MySql, m),
        ] {
            assert!(!changes_lexer_mode(sql, flavor, mode), "{sql}");
        }
        assert!(changes_lexer_mode_midway(
            "PREPARE s FROM 'SET SESSION sql_mode = ''NO_BACKSLASH_ESCAPES'''; EXECUTE s; SELECT 1",
            MySql,
            m
        ));
    }

    #[test]
    fn client_charset_changes() {
        let m = LexerMode::for_flavor(MySql);
        let p = LexerMode::for_flavor(Postgres);
        assert!(changes_client_charset("SET NAMES utf8mb4", MySql, m));
        assert!(changes_client_charset(
            "SET character_set_client = gbk",
            MySql,
            m
        ));
        assert!(changes_client_charset(
            "SET client_encoding = 'UTF8'",
            Postgres,
            p
        ));
        assert!(!changes_client_charset("SET sql_mode = ''", MySql, m));
        assert!(!changes_client_charset("SELECT 1", Postgres, p));
    }

    #[test]
    fn ascii_unsafe_client_charsets() {
        for cs in ["gbk", "GBK", "big5", "cp932", "gb18030", "sjis"] {
            assert!(!client_charset_is_ascii_safe(MySql, cs), "{cs}");
        }
        for cs in [
            "utf8mb4", "utf8mb3", "latin1", "ascii", "ujis", "euckr", "binary",
        ] {
            assert!(client_charset_is_ascii_safe(MySql, cs), "{cs}");
        }
        for cs in [
            "SJIS",
            "SHIFT_JIS_2004",
            "BIG5",
            "GBK",
            "UHC",
            "GB18030",
            "JOHAB",
            "WIN932",
            "Windows-936",
        ] {
            assert!(!client_charset_is_ascii_safe(Postgres, cs), "{cs}");
        }
        for cs in ["UTF8", "LATIN1", "EUC_JP", "SQL_ASCII", "WIN1252"] {
            assert!(client_charset_is_ascii_safe(Postgres, cs), "{cs}");
        }
    }

    #[test]
    fn single_table_selects() {
        let m = LexerMode::for_flavor(MySql);
        let p = LexerMode::for_flavor(Postgres);
        for sql in [
            "SELECT * FROM users",
            "select id, name from shop.users u where id > 5 order by 1 limit 10",
            "SELECT u.id FROM `users` AS u WHERE u.id IN (SELECT user_id FROM orders)",
            "SELECT EXTRACT(YEAR FROM d), id FROM t",
            "SELECT * FROM t FOR UPDATE",
            "SELECT * FROM t;",
        ] {
            assert!(single_table_select(sql, MySql, m).is_some(), "{sql}");
        }
        let parts =
            |sql: &str, flavor, mode| single_table_select(sql, flavor, mode).map(|t| t.parts);
        assert_eq!(
            parts(
                "SELECT * FROM \"Shop\".\"Users\" x WHERE x.id = 1",
                Postgres,
                p
            ),
            Some(vec!["Shop".to_owned(), "Users".to_owned()])
        );
        // Postgres folds unquoted names; MySQL keeps them as written.
        assert_eq!(
            parts("SELECT * FROM Shop.Users", Postgres, p),
            Some(vec!["shop".to_owned(), "users".to_owned()])
        );
        assert_eq!(
            parts("SELECT * FROM db.sch.t", Postgres, p),
            Some(vec!["db".to_owned(), "sch".to_owned(), "t".to_owned()])
        );
        assert_eq!(
            parts("SELECT * FROM `Shop`.Users u", MySql, m),
            Some(vec!["Shop".to_owned(), "Users".to_owned()])
        );
        // Postgres `ONLY t`: the table is still `t`, read without its children.
        let only = single_table_select("SELECT * FROM ONLY public.t x", Postgres, p).unwrap();
        assert_eq!(only.parts, vec!["public".to_owned(), "t".to_owned()]);
        assert!(only.only);
        assert!(
            !single_table_select("SELECT * FROM t", Postgres, p)
                .unwrap()
                .only
        );
        assert!(
            !single_table_select("SELECT * FROM \"only\"", Postgres, p)
                .unwrap()
                .only
        );
        // MySQL has no ONLY: `only` is a table name there, aliased `t`.
        let my = single_table_select("SELECT * FROM only t", MySql, m).unwrap();
        assert_eq!((my.parts, my.only), (vec!["only".to_owned()], false));
        assert_eq!(parts("SELECT * FROM a.b.c.d", Postgres, p), None);
        assert_eq!(parts("SELECT * FROM U&\"t\"", Postgres, p), None);
        for sql in [
            "SELECT a.id, b.email FROM users a JOIN users b ON b.id = a.id + 1",
            "SELECT * FROM users a, users b",
            "SELECT * FROM users NATURAL JOIN orders",
            "SELECT * FROM users LEFT JOIN orders USING (id)",
            "SELECT * FROM (SELECT * FROM users) x",
            "SELECT * FROM users UNION SELECT * FROM users",
            "SELECT * FROM generate_series(1, 3)",
            "SELECT 1",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "SELECT * FROM t; SELECT * FROM u",
            "SELECT * INTO @x FROM t",
            "/*!50000 SELECT * FROM t */",
            "SELECT * FROM t STRAIGHT_JOIN u",
            "TABLE users",
            "",
        ] {
            assert!(single_table_select(sql, MySql, m).is_none(), "{sql}");
        }
    }
}
