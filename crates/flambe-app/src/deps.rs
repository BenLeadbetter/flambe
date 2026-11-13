//! The services effects can reach. Never part of the model.

use std::sync::Arc;

use flambe_aquisition::{FunctionList, Module, read_functions};

use crate::acquisition::Acquisition;

/// How a module's functions are read: from its file on disk in the binary, a
/// fixed list in tests.
///
/// A service rather than a session call because reading and demangling a
/// large binary's symbol table takes a while. The effect runs it on a blocking
/// thread, so it stalls neither the acquisition thread's polls nor a tokio
/// worker.
pub type FunctionSource = Arc<dyn Fn(&Module) -> Result<FunctionList, String> + Send + Sync>;

/// uniflow's `Deps`: `Clone + Send + Sync`, and cheap to clone, because the
/// store hands a copy to every effect.
#[derive(Clone)]
pub struct Deps {
    pub acquisition: Acquisition,
    pub functions: FunctionSource,
}

impl Deps {
    /// Acquisition as given, with functions read from disk.
    pub fn new(acquisition: Acquisition) -> Deps {
        Deps {
            acquisition,
            functions: Arc::new(|module| read_functions(module).map_err(|e| e.to_string())),
        }
    }
}
