//! `hx-ask-goal <folder> <request>...`: the program behind the `ask` script of a session or of
//! a program of an instrument.

use std::path::Path;

use hx_bench::ask::client;

fn main() {
    let mut args = std::env::args().skip(1);
    let folder = args.next().unwrap_or_default();
    let request: Vec<String> = args.collect();
    std::process::exit(client(Path::new(&folder), &request));
}
