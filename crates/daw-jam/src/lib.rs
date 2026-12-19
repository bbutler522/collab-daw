//! Live jamming: playing together in real time.
//!
//! Each player monitors themselves locally with no added delay and hears
//! everyone else a little later (see [`delay`]). Audio travels peer to peer
//! as 10 ms Opus packets over WebRTC data channels, with STUN to find a
//! direct path and TURN as a fallback; the sync server only relays the
//! connection setup and vouches for each player's project role.
//!
//! The engine side is lock-free (`daw_engine::jam_io`): this crate reads
//! what the player sends from rings the audio and input callbacks write,
//! and writes what they hear into a playout ring by device frame. Packets
//! are stamped with the sender's clock; ping/pong round trips give every
//! pair of players their clock offset ([`clock`]), so a packet can be laid
//! at exactly the moment it should be heard.
//!
//! Recording during a jam is unchanged: each player records their own
//! input at full quality, and takes reach everyone through the project as
//! usual. The jam stream is only for listening.

pub mod clock;
pub mod codec;
pub mod delay;
pub mod packet;
mod session;

pub use delay::JamMode;
pub use session::{
    IceServer, JamConfig, JamError, JamSession, JamStats, PeerInfo, PeerStats, TransportCmd,
    TransportFn,
};
