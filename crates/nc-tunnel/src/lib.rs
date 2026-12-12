//! SSH tunnel: an SSH session to a bastion that forwards a loopback listener
//! to a database host over `direct-tcpip` channels.
//!
//! * [`known_hosts`]: host key fingerprints and the known-hosts check.
//! * [`Tunnel`]: start / status / close; reconnects with backoff on session loss.

mod auth;
pub mod known_hosts;
mod tunnel;

pub use known_hosts::{HostKeyInfo, HostKeyVerifier, KnownHostEntry, KnownHostStatus, check_known};
pub use tunnel::{Tunnel, TunnelSpec, TunnelStatus};
