//! Puts a Python file on a metor-db server as a notebook.
//!
//! `cargo run -p metor-notebook --example put_notebook ADDR NAME FILE`

use metor_notebook::{file, store};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [addr, name, path] = &args[..] else {
        return Err("give an address, a name and a file".into());
    };
    let document = file::read(&std::fs::read_to_string(path)?)?;
    futures_lite::future::block_on(store::publish(addr.parse()?, name, document))?;
    println!("{addr} has {name}");
    Ok(())
}
