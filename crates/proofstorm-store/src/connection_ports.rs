//! Remembered local ports for `connect`, so outside tools keep their saved
//! addresses. Keyed by cell name, not instance, so a recreated cell keeps
//! them. A port belongs to at most one endpoint in a workspace.
use super::{Capability, Connection, OptionalExtension, Store, StoreError, params};

pub(super) fn initialize_schema(db: &Connection) -> Result<(), StoreError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS connection_ports(
           workspace_id TEXT NOT NULL, cell TEXT NOT NULL, component TEXT NOT NULL,
           endpoint TEXT NOT NULL, port INTEGER NOT NULL,
           PRIMARY KEY(workspace_id, cell, component, endpoint),
           UNIQUE(workspace_id, port));",
    )?;
    Ok(())
}

/// The cell, component and endpoint a remembered port belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortOwner {
    pub cell: String,
    pub component: String,
    pub endpoint: String,
}

impl std::fmt::Display for PortOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}:{}", self.cell, self.component, self.endpoint)
    }
}

impl Store {
    pub fn remembered_port(
        &self,
        workspace: &str,
        principal: &str,
        owner: &PortOwner,
    ) -> Result<Option<u16>, StoreError> {
        self.authorize(workspace, principal, Capability::CellConnect)?;
        Ok(self
            .lock()?
            .query_row(
                "SELECT port FROM connection_ports WHERE workspace_id=?1 AND cell=?2 AND component=?3 AND endpoint=?4",
                params![workspace, owner.cell, owner.component, owner.endpoint],
                |row| row.get::<_, u16>(0),
            )
            .optional()?)
    }

    pub fn port_owner(
        &self,
        workspace: &str,
        principal: &str,
        port: u16,
    ) -> Result<Option<PortOwner>, StoreError> {
        self.authorize(workspace, principal, Capability::CellConnect)?;
        Ok(self
            .lock()?
            .query_row(
                "SELECT cell,component,endpoint FROM connection_ports WHERE workspace_id=?1 AND port=?2",
                params![workspace, port],
                |row| {
                    Ok(PortOwner {
                        cell: row.get(0)?,
                        component: row.get(1)?,
                        endpoint: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Record `port` for `owner`, replacing its earlier port. Refuses a port
    /// another endpoint already remembers.
    pub fn remember_port(
        &self,
        workspace: &str,
        principal: &str,
        owner: &PortOwner,
        port: u16,
    ) -> Result<(), StoreError> {
        self.authorize(workspace, principal, Capability::CellConnect)?;
        let db = self.lock()?;
        let taken: Option<(String, String, String)> = db
            .query_row(
                "SELECT cell,component,endpoint FROM connection_ports WHERE workspace_id=?1 AND port=?2",
                params![workspace, port],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((cell, component, endpoint)) = taken
            && (cell != owner.cell || component != owner.component || endpoint != owner.endpoint)
        {
            return Err(StoreError::CellUpdate {
                code: "connection_port_remembered",
                message: format!(
                    "port {port} is remembered for {cell}/{component}:{endpoint}; choose another port"
                ),
            });
        }
        db.execute(
            "INSERT INTO connection_ports(workspace_id,cell,component,endpoint,port) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(workspace_id,cell,component,endpoint) DO UPDATE SET port=excluded.port",
            params![workspace, owner.cell, owner.component, owner.endpoint, port],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::PortOwner;
    use crate::{Capability, Store, Workspace};

    fn owner(cell: &str, endpoint: &str) -> PortOwner {
        PortOwner {
            cell: cell.into(),
            component: "lnd".into(),
            endpoint: endpoint.into(),
        }
    }

    #[test]
    fn a_port_is_remembered_per_endpoint_and_never_shared() {
        let store = Store::memory().unwrap();
        store
            .put_workspace(&Workspace {
                id: "local".into(),
                name: "local".into(),
            })
            .unwrap();
        store.put_principal("developer").unwrap();
        store
            .grant("local", "developer", Capability::CellConnect)
            .unwrap();
        let rpc = owner("demo", "rpc");
        assert_eq!(
            store.remembered_port("local", "developer", &rpc).unwrap(),
            None
        );
        store
            .remember_port("local", "developer", &rpc, 40_001)
            .unwrap();
        assert_eq!(
            store.remembered_port("local", "developer", &rpc).unwrap(),
            Some(40_001)
        );
        assert_eq!(
            store.port_owner("local", "developer", 40_001).unwrap(),
            Some(rpc.clone())
        );
        let error = store
            .remember_port("local", "developer", &owner("demo", "rest"), 40_001)
            .unwrap_err()
            .to_string();
        assert!(error.contains("demo/lnd:rpc"), "{error}");
        store
            .remember_port("local", "developer", &rpc, 40_002)
            .unwrap();
        assert_eq!(
            store.port_owner("local", "developer", 40_001).unwrap(),
            None
        );
    }
}
