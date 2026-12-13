//! Registry of the datasource drivers available to the app.

use crate::config::DataSourceKind;
use crate::driver::{Driver, DriverInfo};
use crate::error::{NcError, NcResult, codes};
use std::sync::Arc;

/// Drivers keyed by [`DataSourceKind`], in registration order.
#[derive(Default, Clone)]
pub struct DriverRegistry {
    drivers: Vec<Arc<dyn Driver>>,
}

impl DriverRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a driver, replacing any driver already registered for the same kind.
    pub fn register(&mut self, driver: Arc<dyn Driver>) {
        let kind = driver.info().kind;
        match self.drivers.iter_mut().find(|d| d.info().kind == kind) {
            Some(slot) => *slot = driver,
            None => self.drivers.push(driver),
        }
    }

    /// The driver for `kind`, or `driver.not_registered` with param `kind`.
    pub fn get(&self, kind: DataSourceKind) -> NcResult<Arc<dyn Driver>> {
        self.drivers
            .iter()
            .find(|d| d.info().kind == kind)
            .cloned()
            .ok_or_else(|| {
                NcError::new(codes::DRIVER_NOT_REGISTERED).with_param("kind", format!("{kind:?}"))
            })
    }

    pub fn infos(&self) -> Vec<DriverInfo> {
        self.drivers.iter().map(|d| d.info().clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionConfig;
    use crate::driver::{Capabilities, ConnectParams, Connection, Paradigm};
    use async_trait::async_trait;

    struct StubDriver(DriverInfo);

    #[async_trait]
    impl Driver for StubDriver {
        fn info(&self) -> &DriverInfo {
            &self.0
        }
        fn validate(&self, _cfg: &ConnectionConfig) -> NcResult<()> {
            Ok(())
        }
        async fn connect(&self, _params: ConnectParams) -> NcResult<Box<dyn Connection>> {
            Err(NcError::new("db.connect_failed"))
        }
    }

    fn stub(kind: DataSourceKind, name: &'static str) -> Arc<dyn Driver> {
        Arc::new(StubDriver(DriverInfo {
            kind,
            display_name: name,
            default_port: 1,
            paradigm: Paradigm::Sql,
            capabilities: Capabilities::QUERY,
        }))
    }

    #[test]
    fn registry_returns_registered_driver() {
        let mut r = DriverRegistry::new();
        r.register(stub(DataSourceKind::MySql, "MySQL"));
        r.register(stub(DataSourceKind::Postgres, "PostgreSQL"));
        let d = r.get(DataSourceKind::Postgres).unwrap();
        assert_eq!(d.info().display_name, "PostgreSQL");
        let names: Vec<_> = r.infos().iter().map(|i| i.display_name).collect();
        assert_eq!(names, ["MySQL", "PostgreSQL"]);
    }

    #[test]
    fn registry_register_replaces_same_kind() {
        let mut r = DriverRegistry::new();
        r.register(stub(DataSourceKind::MySql, "old"));
        r.register(stub(DataSourceKind::MySql, "new"));
        assert_eq!(r.infos().len(), 1);
        assert_eq!(
            r.get(DataSourceKind::MySql).unwrap().info().display_name,
            "new"
        );
    }

    #[test]
    fn registry_missing_kind_errors() {
        let mut r = DriverRegistry::new();
        r.register(stub(DataSourceKind::MySql, "MySQL"));
        let e = r.get(DataSourceKind::Postgres).err().unwrap();
        assert_eq!(e.code, codes::DRIVER_NOT_REGISTERED);
        assert_eq!(e.code, "driver.not_registered");
        assert_eq!(e.params["kind"], "Postgres");
    }
}
