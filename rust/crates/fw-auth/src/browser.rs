#![forbid(unsafe_code)]

use crate::auth_store;
#[derive(Clone, PartialEq, Eq)]
pub enum Browser {
    Peer([u8; auth_store::DIGEST_BYTES], Option<std::net::IpAddr>),
    Legacy,
    Denied,
    RemoteLoginDisabled,
    Session([u8; auth_store::DIGEST_BYTES]),
    /// SHA-256 of a paired browser token already checked against its exact origin.
    Paired([u8; 32]),
    /// SHA-256 of a device key that is current in the device store.
    Device([u8; auth_store::DIGEST_BYTES]),
}
pub fn credential<'a>(header: Option<&'a str>, cookie_name: &str) -> Option<&'a str> {
    let mut id = None;
    for pair in header?.split(';') {
        let pair = pair.trim_matches([' ', '\t']);
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=')?;
        if name == cookie_name && id.replace(value).is_some() {
            return None;
        }
    }
    id
}
