//! Which ports the containers on a node hold. Docker keeps a container's ports bound until it stops, so a
//! port that moved between a master and a split in the database still belongs to the old container, and
//! a server started on it before that one stopped fails with "port is already allocated".

use crate::pool::TransferableAllocation;
use shared::{
    State,
    models::{
        ByUuid,
        node::Node,
        node_allocation::NodeAllocation,
        server::{Server, ServerStatus},
    },
};
use std::{net::IpAddr, time::Duration};
use wings_api::{ServerPowerAction, ports_used::get::Response200 as UsedPorts};

const NODE_TIMEOUT: Duration = Duration::from_secs(3);

/// The ports containers hold on `ips` right now. Unlike the panel's `Node::used_ports` never cached.
async fn used_ports(state: &State, node: &Node, ips: &[IpAddr]) -> Result<UsedPorts, anyhow::Error> {
    let client = node.api_client(&state.database).await?;
    let query = wings_api::ports_used::get::Query {
        ip: Some(
            ips.iter()
                .map(|ip| compact_str::format_compact!("{ip}"))
                .collect(),
        ),
        ..Default::default()
    };

    Ok(tokio::time::timeout(NODE_TIMEOUT, client.get_ports_used(&query)).await??)
}

fn holds(used: &UsedPorts, ip: IpAddr, port: i32) -> bool {
    used.used
        .get(compact_str::format_compact!("{ip}").as_str())
        .is_some_and(|ports| ports.iter().any(|used| used.port as i32 == port))
}

fn held_by(used: &UsedPorts, server_uuid: uuid::Uuid) -> bool {
    used.used
        .values()
        .flatten()
        .any(|used| used.server == Some(server_uuid))
}

/// Whether a container on `server`'s node holds each of `allocations`. A port counts as held when the
/// node couldn't be asked.
pub async fn in_use(
    state: &State,
    server: &Server,
    allocations: &[TransferableAllocation],
) -> Vec<bool> {
    if allocations.is_empty() {
        return Vec::new();
    }

    let used = async {
        let mut ips = allocations
            .iter()
            .map(|allocation| allocation.ip.parse())
            .collect::<Result<Vec<IpAddr>, _>>()?;
        ips.sort();
        ips.dedup();

        let node = server.node.fetch_cached(&state.database).await?;
        used_ports(state, &node, &ips).await
    }
    .await;

    match used {
        Ok(used) => allocations
            .iter()
            .map(|allocation| {
                allocation
                    .ip
                    .parse()
                    .is_ok_and(|ip| holds(&used, ip, allocation.port))
            })
            .collect(),
        Err(err) => {
            tracing::debug!(node = %server.node.uuid, "failed to read the node's used ports: {err:#}");
            vec![true; allocations.len()]
        }
    }
}

/// Which spare port a split takes when nobody chose one (`None`: a new port). `in_use` says for each
/// spare port whether a container still holds it. One the split can start on right away goes first,
/// then a new port; a held one only when the master lets go of it (`releasing`) or nothing else is left.
pub fn default_spare_port(in_use: &[bool], releasing: bool, new_port: bool) -> Option<usize> {
    if let Some(free) = in_use.iter().position(|in_use| !in_use) {
        return Some(free);
    }

    (!in_use.is_empty() && (releasing || !new_port)).then_some(0)
}

/// A free allocation on the master's node for a split's primary allocation, preferring the master's IP.
/// `None` when the node has none left.
pub async fn free_allocation(
    state: &State,
    master: &Server,
) -> Result<Option<uuid::Uuid>, anyhow::Error> {
    let node = master.node.fetch_cached(&state.database).await?;
    let exclude = NodeAllocation::used_by_node_any_ip(state, &node).await?;

    Ok(sqlx::query_scalar(
        r#"
        SELECT node_allocations.uuid
        FROM node_allocations
        LEFT JOIN server_allocations ON server_allocations.allocation_uuid = node_allocations.uuid
        WHERE node_allocations.node_uuid = $1
          AND server_allocations.uuid IS NULL
          AND NOT (node_allocations.uuid = ANY($3))
        ORDER BY (node_allocations.ip = $2) DESC NULLS LAST, RANDOM()
        LIMIT 1
        "#,
    )
    .bind(master.node.uuid)
    .bind(master.allocation.as_ref().map(|primary| primary.allocation.ip))
    .bind(&exclude)
    .fetch_optional(state.database.read())
    .await?)
}

/// Starts a split that took over a port its master was still holding: once its install is done and
/// no container holds the port any more. Wings' own start after the install doesn't wait for the port.
/// Lives in this process only; after a panel restart in between the split has to be started by hand.
pub fn start_when_free(state: State, split_uuid: uuid::Uuid, port: TransferableAllocation) {
    const POLL: Duration = Duration::from_secs(3);
    const GIVE_UP: Duration = Duration::from_secs(6 * 60 * 60);

    tokio::spawn(async move {
        let started = tokio::time::Instant::now();

        while started.elapsed() < GIVE_UP {
            tokio::time::sleep(POLL).await;

            let split = match Server::by_uuid_optional(&state.database, split_uuid).await {
                Ok(Some(split)) => split,
                Ok(None) => return,
                Err(err) => {
                    tracing::debug!(split = %split_uuid, "failed to load a split waiting for its port: {err:?}");
                    continue;
                }
            };
            match split.status {
                Some(ServerStatus::Installing) => continue,
                Some(_) => return,
                None => {}
            }

            let start = async {
                let node = split.node.fetch_cached(&state.database).await?;
                let ip = port.ip.parse()?;
                let used = used_ports(&state, &node, &[ip]).await?;
                if held_by(&used, split_uuid) {
                    // started by someone in the meantime
                    return Ok(true);
                }
                if holds(&used, ip, port.port) {
                    return Ok(false);
                }

                node.api_client(&state.database)
                    .await?
                    .post_servers_server_power(
                        split_uuid,
                        &wings_api::servers_server_power::post::RequestBody {
                            action: ServerPowerAction::Start,
                            wait_seconds: None,
                        },
                    )
                    .await?;

                Ok::<_, anyhow::Error>(true)
            };
            match start.await {
                Ok(true) => return,
                Ok(false) => {}
                Err(err) => {
                    tracing::debug!(split = %split_uuid, "failed to start a split waiting for its port: {err:#}");
                }
            }
        }

        tracing::warn!(split = %split_uuid, "gave up starting the split: its port {}:{} was never released", port.ip, port.port);
    });
}

/// The IPs of a server's ports.
pub async fn ips_of(state: &State, server_uuid: uuid::Uuid) -> Result<Vec<IpAddr>, anyhow::Error> {
    let ips: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT host(na.ip)
        FROM server_allocations sa
        JOIN node_allocations na ON na.uuid = sa.allocation_uuid
        WHERE sa.server_uuid = $1
        "#,
    )
    .bind(server_uuid)
    .fetch_all(state.database.read())
    .await?;

    Ok(ips.iter().map(|ip| ip.parse()).collect::<Result<_, _>>()?)
}

/// Waits until no container of the deleted split `split_uuid` holds a port on `ips`: Wings answers a
/// delete before the container is gone, and the master must not start on a returned port until then.
/// `false` when it still did after half a minute.
pub async fn wait_until_released(
    state: &State,
    master: &Server,
    split_uuid: uuid::Uuid,
    ips: &[IpAddr],
) -> Result<bool, anyhow::Error> {
    const POLL: Duration = Duration::from_millis(500);
    const ATTEMPTS: u32 = 60;

    let node = master.node.fetch_cached(&state.database).await?;
    for _ in 0..ATTEMPTS {
        if !held_by(&used_ports(state, &node, ips).await?, split_uuid) {
            return Ok(true);
        }
        tokio::time::sleep(POLL).await;
    }

    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: uuid::Uuid = uuid::Uuid::from_u128(1);
    const SPLIT: uuid::Uuid = uuid::Uuid::from_u128(2);

    fn used() -> UsedPorts {
        serde_json::from_value(serde_json::json!({
            "used": {
                "172.30.0.1": [{ "port": 25700, "server": MASTER }, { "port": 25701, "server": MASTER }],
                "::1": [{ "port": 25565, "server": null }],
            },
        }))
        .unwrap()
    }

    #[test]
    fn a_port_is_held_per_ip() {
        let used = used();
        let (v4, v6): (IpAddr, IpAddr) = ("172.30.0.1".parse().unwrap(), "::1".parse().unwrap());

        assert!(holds(&used, v4, 25701));
        assert!(!holds(&used, v4, 25702));
        assert!(!holds(&used, v6, 25701));
        assert!(holds(&used, v6, 25565));
        assert!(!holds(&used, "10.0.0.1".parse().unwrap(), 25701));

        assert!(held_by(&used, MASTER));
        assert!(!held_by(&used, SPLIT));
    }

    // An offline master holds nothing: its spare port goes to the split, as before 1.5.6.
    #[test]
    fn a_free_spare_port_is_taken_first() {
        assert_eq!(default_spare_port(&[false, false], false, true), Some(0));
        // only the second one was added after the master started
        assert_eq!(default_spare_port(&[true, false], false, true), Some(1));
        assert_eq!(default_spare_port(&[true, false], true, true), Some(1));
    }

    #[test]
    fn a_held_spare_port_gives_way_to_a_new_one() {
        assert_eq!(default_spare_port(&[true, true], false, true), None);
        // the master is restarted, stopped or killed right after
        assert_eq!(default_spare_port(&[true, true], true, true), Some(0));
        // no slot or no free port on the node: the caller has to say the split can't start yet
        assert_eq!(default_spare_port(&[true, true], false, false), Some(0));
    }

    #[test]
    fn without_spare_ports_a_split_gets_a_new_one() {
        assert_eq!(default_spare_port(&[], false, true), None);
        assert_eq!(default_spare_port(&[], true, false), None);
    }
}
