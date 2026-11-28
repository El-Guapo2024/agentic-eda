//! The autorouter: FreeRouting's maze search over rooms and doors, and
//! what drives it. Ported from `app.freerouting.autoroute`.

pub mod batch;
pub mod connection;
pub mod control;
pub mod distance;
pub mod engine;
pub mod fanout;
pub mod locate;
pub mod maze;
pub mod optimize;
pub mod shove_trace;

pub use control::{Control, ViaMask};
pub use distance::DestinationDistance;
