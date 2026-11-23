//! Time reading a binary's function list, as the symbol browser does on
//! attach: `cargo run --release -p flambe-acquisition --example read-functions -- <path>`.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use flambe_acquisition::symbols::{Module, read_functions};

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: read-functions <path>");
    let module = Module {
        name: "target".into(),
        path: Some(Arc::from(Path::new(&path))),
        base: 0x1_0000_0000,
        size: 0,
    };
    let began = Instant::now();
    let list = read_functions(&module).expect("read the functions");
    println!("{} functions in {:?}", list.len(), began.elapsed());
}
