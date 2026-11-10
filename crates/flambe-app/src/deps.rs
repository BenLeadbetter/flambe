//! The services effects can reach. Never part of the model.

use crate::acquisition::Acquisition;

/// uniflow's `Deps`: `Clone + Send + Sync`, and cheap to clone, because the
/// store hands a copy to every effect.
#[derive(Clone)]
pub struct Deps {
    pub acquisition: Acquisition,
}
