//! The id a client gives one request, so that sending it again is the same
//! request: the transaction id of a new event.

use rand::RngCore;

/// A fresh id, `mp-` and 32 hex digits of randomness.
pub fn mint() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("mp-{hex}")
}
