//! Production safety gate (spec §10): decides whether a classified statement
//! runs right away, needs confirmation, or is blocked.

use crate::config::Environment;
use crate::error::codes;
use crate::sql::{DangerReason, StatementKind};
use serde::Serialize;

/// Why the user must confirm a statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum ConfirmReason {
    Dangerous(DangerReason),
    ProdWrite,
}

/// What to do before sending a statement to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum SafetyDecision {
    Allow,
    Confirm { reason: ConfirmReason },
    ConfirmTypeName { reason: ConfirmReason, name: String },
    Block { code: &'static str },
}

/// Applies the spec §10 rules, first match wins:
///
/// 1. read-only connection and a write (including [`StatementKind::Unknown`]
///    and every danger): [`SafetyDecision::Block`];
/// 2. on Prod, a danger with a [`DangerReason::confirm_name`] (`DROP
///    DATABASE`, `DROP TABLE`, Postgres `DROP SCHEMA`, Redis `FLUSHALL`):
///    [`SafetyDecision::ConfirmTypeName`] with that name;
/// 3. any other danger, in every environment: [`SafetyDecision::Confirm`];
/// 4. write, DDL or unknown on Prod: confirm with [`ConfirmReason::ProdWrite`];
/// 5. otherwise [`SafetyDecision::Allow`].
pub fn evaluate(kind: &StatementKind, env: Environment, read_only: bool) -> SafetyDecision {
    if read_only && kind.is_write() {
        return SafetyDecision::Block {
            code: codes::SAFETY_READ_ONLY_BLOCKED,
        };
    }
    let prod = env == Environment::Prod;
    match kind {
        StatementKind::Dangerous(reason) => {
            let confirm = ConfirmReason::Dangerous(reason.clone());
            match reason.confirm_name().filter(|_| prod) {
                Some(name) => SafetyDecision::ConfirmTypeName {
                    reason: confirm,
                    name: name.to_owned(),
                },
                None => SafetyDecision::Confirm { reason: confirm },
            }
        }
        StatementKind::Write | StatementKind::Ddl | StatementKind::Unknown if prod => {
            SafetyDecision::Confirm {
                reason: ConfirmReason::ProdWrite,
            }
        }
        StatementKind::Read
        | StatementKind::Write
        | StatementKind::Ddl
        | StatementKind::Unknown => SafetyDecision::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Environment::{Dev, Other, Prod, Staging};

    fn drop_table() -> StatementKind {
        StatementKind::Dangerous(DangerReason::DropTable {
            name: "order".into(),
        })
    }

    fn delete_all() -> StatementKind {
        StatementKind::Dangerous(DangerReason::DeleteWithoutWhere { table: "t".into() })
    }

    const BLOCK: SafetyDecision = SafetyDecision::Block {
        code: codes::SAFETY_READ_ONLY_BLOCKED,
    };

    fn prod_write() -> SafetyDecision {
        SafetyDecision::Confirm {
            reason: ConfirmReason::ProdWrite,
        }
    }

    #[test]
    fn brief_table() {
        use StatementKind::{Read, Write};
        assert_eq!(evaluate(&Read, Prod, true), SafetyDecision::Allow);
        assert_eq!(evaluate(&Write, Dev, true), BLOCK);
        assert_eq!(evaluate(&Write, Prod, false), prod_write());
        assert_eq!(
            evaluate(&drop_table(), Prod, false),
            SafetyDecision::ConfirmTypeName {
                reason: ConfirmReason::Dangerous(DangerReason::DropTable {
                    name: "order".into()
                }),
                name: "order".into(),
            }
        );
        assert_eq!(
            evaluate(&delete_all(), Dev, false),
            SafetyDecision::Confirm {
                reason: ConfirmReason::Dangerous(DangerReason::DeleteWithoutWhere {
                    table: "t".into()
                }),
            }
        );
        assert_eq!(evaluate(&Write, Dev, false), SafetyDecision::Allow);
    }

    #[test]
    fn read_only_blocks_every_write_kind_in_every_environment() {
        for env in [Dev, Staging, Prod, Other] {
            for kind in [
                StatementKind::Write,
                StatementKind::Ddl,
                StatementKind::Unknown,
                drop_table(),
                delete_all(),
            ] {
                assert_eq!(evaluate(&kind, env, true), BLOCK, "{kind:?} on {env:?}");
            }
            assert_eq!(
                evaluate(&StatementKind::Read, env, true),
                SafetyDecision::Allow
            );
        }
    }

    #[test]
    fn prod_confirms_every_write() {
        for kind in [
            StatementKind::Write,
            StatementKind::Ddl,
            StatementKind::Unknown,
        ] {
            assert_eq!(evaluate(&kind, Prod, false), prod_write(), "{kind:?}");
            for env in [Dev, Staging, Other] {
                assert_eq!(
                    evaluate(&kind, env, false),
                    SafetyDecision::Allow,
                    "{kind:?} {env:?}"
                );
            }
        }
    }

    #[test]
    fn drop_database_on_prod_requires_typing_the_name() {
        let reason = DangerReason::DropDatabase {
            name: "shop".into(),
        };
        assert_eq!(
            evaluate(&StatementKind::Dangerous(reason.clone()), Prod, false),
            SafetyDecision::ConfirmTypeName {
                reason: ConfirmReason::Dangerous(reason),
                name: "shop".into(),
            }
        );
    }

    #[test]
    fn pg_drop_schema_on_prod_requires_typing_the_name() {
        let reason = DangerReason::DropOther {
            kind: "schema".into(),
            name: "shop".into(),
        };
        let kind = StatementKind::Dangerous(reason.clone());
        assert_eq!(
            evaluate(&kind, Prod, false),
            SafetyDecision::ConfirmTypeName {
                reason: ConfirmReason::Dangerous(reason.clone()),
                name: "shop".into(),
            }
        );
        assert_eq!(
            evaluate(&kind, Dev, false),
            SafetyDecision::Confirm {
                reason: ConfirmReason::Dangerous(reason),
            }
        );
        let view = DangerReason::DropOther {
            kind: "view".into(),
            name: "v".into(),
        };
        assert_eq!(
            evaluate(&StatementKind::Dangerous(view.clone()), Prod, false),
            SafetyDecision::Confirm {
                reason: ConfirmReason::Dangerous(view),
            }
        );
    }

    #[test]
    fn other_dangers_confirm_everywhere_without_typing() {
        let reasons = [
            DangerReason::DropDatabase {
                name: "shop".into(),
            },
            DangerReason::DropTable { name: "t".into() },
            DangerReason::DropOther {
                kind: "view".into(),
                name: "v".into(),
            },
            DangerReason::DropOther {
                kind: "schema".into(),
                name: "s".into(),
            },
            DangerReason::Truncate { name: "t".into() },
            DangerReason::DeleteWithoutWhere { table: "t".into() },
            DangerReason::UpdateWithoutWhere { table: "t".into() },
        ];
        for reason in reasons {
            let type_name = reason.confirm_name().is_some();
            for env in [Dev, Staging, Prod, Other] {
                if type_name && env == Prod {
                    continue;
                }
                assert_eq!(
                    evaluate(&StatementKind::Dangerous(reason.clone()), env, false),
                    SafetyDecision::Confirm {
                        reason: ConfirmReason::Dangerous(reason.clone()),
                    },
                    "{reason:?} on {env:?}"
                );
            }
        }
    }

    #[test]
    fn script_with_several_typed_name_drops_asks_for_all_names() {
        let kind = crate::sql::classify(
            "DROP TABLE tmp_x; DROP DATABASE shop",
            crate::SqlFlavor::MySql,
        );
        assert_eq!(
            evaluate(&kind, Prod, false),
            SafetyDecision::ConfirmTypeName {
                reason: ConfirmReason::Dangerous(DangerReason::DropDatabase {
                    name: "tmp_x, shop".into()
                }),
                name: "tmp_x, shop".into(),
            }
        );
    }

    #[test]
    fn evaluate_flush_rules() {
        let all = StatementKind::Dangerous(DangerReason::FlushAll {
            name: "prod-redis".into(),
        });
        assert!(
            matches!(evaluate(&all, Environment::Prod, false), SafetyDecision::ConfirmTypeName { name, .. } if name == "prod-redis")
        );
        let db = StatementKind::Dangerous(DangerReason::FlushDb { db: 3 });
        assert!(matches!(
            evaluate(&db, Environment::Dev, false),
            SafetyDecision::Confirm { .. }
        ));
        assert!(matches!(
            evaluate(&all, Environment::Dev, true),
            SafetyDecision::Block { .. }
        ));
        // Off Prod, FLUSHALL needs a plain confirmation; FLUSHDB never a typed name.
        assert!(matches!(
            evaluate(&all, Environment::Staging, false),
            SafetyDecision::Confirm { .. }
        ));
        assert!(matches!(
            evaluate(&db, Environment::Prod, false),
            SafetyDecision::Confirm { .. }
        ));
    }

    #[test]
    fn browser_deletes_confirm_in_every_environment() {
        for reason in [
            DangerReason::DeleteKeys { count: 1 },
            DangerReason::DeleteDocuments {
                collection: "orders".into(),
                count: 2,
            },
        ] {
            assert_eq!(reason.confirm_name(), None);
            for env in [Dev, Staging, Prod, Other] {
                assert_eq!(
                    evaluate(&StatementKind::Dangerous(reason.clone()), env, false),
                    SafetyDecision::Confirm {
                        reason: ConfirmReason::Dangerous(reason.clone()),
                    }
                );
            }
        }
        assert_eq!(
            serde_json::to_value(DangerReason::DeleteDocuments {
                collection: "orders".into(),
                count: 2
            })
            .unwrap(),
            serde_json::json!({"t": "delete_documents", "v": {"collection": "orders", "count": 2}})
        );
        assert_eq!(
            serde_json::to_value(DangerReason::FlushDb { db: 3 }).unwrap(),
            serde_json::json!({"t": "flush_db", "v": {"db": 3}})
        );
    }

    #[test]
    fn data_loss_confirms_everywhere_and_blocks_read_only() {
        let reason = DangerReason::DataLoss {
            object: "shop.orders".into(),
        };
        assert_eq!(reason.confirm_name(), None);
        let k = StatementKind::Dangerous(reason);
        for env in [Dev, Staging, Prod, Other] {
            assert!(
                matches!(evaluate(&k, env, false), SafetyDecision::Confirm { .. }),
                "{env:?}"
            );
        }
        assert!(matches!(
            evaluate(&k, Prod, true),
            SafetyDecision::Block { .. }
        ));
        assert_eq!(
            serde_json::to_value(DangerReason::DataLoss {
                object: "shop.orders".into()
            })
            .unwrap(),
            serde_json::json!({"t": "data_loss", "v": {"object": "shop.orders"}})
        );
    }

    #[test]
    fn serializes_tagged() {
        assert_eq!(
            serde_json::to_value(BLOCK).unwrap(),
            serde_json::json!({"t": "block", "v": {"code": "safety.read_only_blocked"}})
        );
        assert_eq!(
            serde_json::to_value(prod_write()).unwrap(),
            serde_json::json!({"t": "confirm", "v": {"reason": {"t": "prod_write"}}})
        );
    }
}
