//! The program `hx`. It has no commands: it opens the window for the folder it is started in.

mod open;

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let code = open::run(&args).unwrap_or_else(|| {
        if matches!(args[0].to_str(), Some("-V" | "--version")) {
            println!("hx {}", env!("CARGO_PKG_VERSION"));
            return 0;
        }
        eprintln!("hx takes no arguments. Go to the folder of your project and type hx.");
        2
    });
    std::process::exit(code);
}
