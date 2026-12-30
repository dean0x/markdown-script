//! The only network policy of a live folder, built from what the folder is permitted to
//! send, and the address of this program, which is never a source.

use std::fmt;
use std::net::Ipv4Addr;

use mds::{AllowItem, Host, NetworkPolicy, Origin, PolicyError};

use crate::trust::Grant;

/// The source that a policy with nothing to send names: the core needs one, and no name
/// below `.invalid` exists. Its closed list is empty, so it permits no request.
const NO_SOURCE: &str = "nothing.invalid";

/// A limit of the core refuses the yes, for example too many origins.
#[derive(Debug)]
pub struct PolicyRefused(pub PolicyError);

impl fmt::Display for PolicyRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the yes of this folder gives no network policy: {}",
            self.0
        )
    }
}

impl std::error::Error for PolicyRefused {}

/// The policy of `grant` for this program, which listens on `own_port`: the origins of
/// the records that can be sent, strict origins, the imports of entries, no effect
/// method, the closed list of those records, and the secrets that the grant took
/// ([`Grant::with_secrets`]) for them. A grant with no record gives a policy
/// that sends nothing. Build it again when the yes or the port changes.
///
/// An origin of the stored yes that is an IP address has its port written, so the yes
/// opens that address also in a private range.
///
/// # Errors
///
/// [`PolicyRefused`] when the core refuses the list.
pub fn folder_policy(grant: &Grant, own_port: u16) -> Result<NetworkPolicy, PolicyRefused> {
    let records = grant.sendable(own_port);
    let mut origins: Vec<&Origin> = Vec::new();
    for record in &records {
        if !origins.contains(&&record.origin) {
            origins.push(&record.origin);
        }
    }
    let mut items = match grant.listed() {
        // The items of a run stay as written: the core opens an address by that form.
        Some(listed) => listed
            .iter()
            .filter(|item| origins.contains(&&item.origin()))
            .cloned()
            .collect(),
        None => origins
            .iter()
            .map(|origin| {
                AllowItem::parse(&format!(
                    "{}://{}:{}",
                    origin.scheme().as_str(),
                    origin.host(),
                    origin.port()
                ))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(PolicyRefused)?,
    };
    if items.is_empty() {
        items.push(AllowItem::parse(NO_SOURCE).map_err(PolicyRefused)?);
    }
    let secrets = grant.policy_secrets(&records);
    let mut policy = NetworkPolicy::new(items)
        .map_err(PolicyRefused)?
        .with_strict_origins(true)
        .with_imports(true)
        .with_closed_list(records);
    for secret in secrets {
        policy = policy.with_secret(secret).map_err(PolicyRefused)?;
    }
    Ok(policy)
}

/// `origin` is an IP address that reaches this computer, with the port of this program.
/// A name is not judged here: no name opens an address of this computer, because no
/// item of the policy is such an address with this port.
pub(crate) fn is_own_address(origin: &Origin, own_port: u16) -> bool {
    let here = |ip: Ipv4Addr| ip.is_loopback() || ip.octets()[0] == 0;
    origin.port() == own_port
        && match origin.host() {
            Host::Name(_) => false,
            Host::V4(ip) => here(*ip),
            Host::V6(ip) => {
                ip.is_loopback() || ip.is_unspecified() || ip.to_ipv4_mapped().is_some_and(here)
            }
            // A form of host that this code does not know is refused on the own port.
            _ => true,
        }
}
