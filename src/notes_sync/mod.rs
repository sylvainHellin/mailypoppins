//! The notes on mail between two machines (PERSO-373): each account keeps
//! its notes in a folder of its own server, one message per version of a
//! note, which every machine's daemon merges with its `notes.json` at each
//! sync ([`crate::daemon::notes::sync_account`]).

pub mod wire;
