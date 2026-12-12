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
/// 2. `DROP DATABASE` / `DROP TABLE` on Prod: [`SafetyDecision::ConfirmTypeName`]
///    with the object's name;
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
        StatementKind::Dangerous(
            reason @ (DangerReason::DropDatabase { name } | DangerReason::DropTable { name }),
        ) if prod => SafetyDecision::ConfirmTypeName {
            reason: ConfirmReason::Dangerous(reason.clone()),
            name: name.clone(),
        },
        StatementKind::Dangerous(reason) => SafetyDecision::Confirm {
            reason: ConfirmReason::Dangerous(reason.clone()),
        },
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
    fn other_dangers_confirm_everywhere_without_typing() {
        let reasons = [
            DangerReason::DropDatabase {
                name: "shop".into(),
            },
            DangerReason::DropTable { name: "t".into() },
            DangerReason::DropOther {
                kind: "VIEW".into(),
                name: "v".into(),
            },
            DangerReason::Truncate { name: "t".into() },
            DangerReason::DeleteWithoutWhere { table: "t".into() },
            DangerReason::UpdateWithoutWhere { table: "t".into() },
        ];
        for reason in reasons {
            let type_name = matches!(
                reason,
                DangerReason::DropDatabase { .. } | DangerReason::DropTable { .. }
            );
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
