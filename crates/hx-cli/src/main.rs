use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "hx", about = "Swarmness harness CLI")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Submit a commit for measurement.
    Measure,
    /// Compute the chance to pass for a tree.
    Chance,
    /// Run environment and tool readiness checks.
    Doctor,
    /// Record an owner attestation.
    Attest,
    /// Run milestone or pack conformance tests.
    Test,
}

fn main() {
    let cli = Cli::parse();
    eprintln!(
        "hx {}: {:?} is not yet implemented",
        hx_core::crate_version(),
        cli.command
    );
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_measure_subcommand() {
        let cli = Cli::try_parse_from(["hx", "measure"]).expect("valid subcommand");
        assert!(matches!(cli.command, Command::Measure));
    }
}
