use super::*;
use crate::{auth_store::peer_links, http::BearerToken, storage::invalid};
use std::{io, path::Path};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Link {
    name: String,
    ip: Ipv4Addr,
    port: u16,
    session: Option<String>,
}

type Links = BTreeMap<String, PeerEndpoint>;

impl PeerCache {
    pub(in crate::workload_balancer) fn restore(root: &Path) -> Self {
        let links = load(root);
        Self {
            state_dir: Some(root.to_owned()),
            links_unavailable: links.is_err(),
            links: links.unwrap_or_else(|_| {
                eprintln!("peer links unavailable, re-link required");
                Links::new()
            }),
            ..Default::default()
        }
    }

    pub(super) fn persist(&self, links: &Links) -> io::Result<()> {
        let root = self
            .state_dir
            .as_ref()
            .ok_or_else(|| invalid("missing peer store"))?;
        let rows = links
            .values()
            .map(|e| {
                Ok(Link {
                    name: e.name.clone(),
                    ip: e.ip.parse().map_err(|_| invalid("invalid peer address"))?,
                    port: e.config.port,
                    session: e.session.as_ref().map(|t| t.raw_token().to_owned()),
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        peer_links::save(root, &serde_json::to_vec(&rows)?)
    }
}

pub(super) fn load(root: &Path) -> io::Result<Links> {
    let mut links = Links::new();
    let Some(bytes) = peer_links::load(root)? else {
        return Ok(links);
    };
    for row in serde_json::from_slice::<Vec<Link>>(&bytes)? {
        if !valid_host(&row.name)
            || !private(row.ip)
            || row.port == 0
            || links.len() >= MAX_CONFIGURED_PEERS
            || links.contains_key(&row.name)
        {
            return Err(invalid("invalid peer link"));
        }
        links.insert(
            row.name.clone(),
            PeerEndpoint {
                name: row.name,
                ip: row.ip.to_string(),
                config: PeerConfig { port: row.port },
                session: row
                    .session
                    .as_deref()
                    .map(BearerToken::new)
                    .transpose()?
                    .map(Arc::new),
            },
        );
    }
    Ok(links)
}
