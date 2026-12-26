//! `hx` is started without anything after it.

use std::process::Command;

#[test]
fn hx_says_its_version_and_takes_nothing_else() {
    let hx = |argument: &str| {
        let mut hx = Command::new(env!("CARGO_BIN_EXE_hx"));
        // Nothing here may reach the goals of whoever runs the tests.
        let hx = hx.arg(argument).env("HX_ROOT", "/nowhere");
        let out = hx.output().unwrap();
        let [said, error] = [out.stdout, out.stderr].map(|o| String::from_utf8(o).unwrap());
        (out.status.code(), said, error)
    };
    for argument in ["--version", "-V"] {
        let version = concat!("hx ", env!("CARGO_PKG_VERSION"), "\n");
        assert_eq!(hx(argument), (Some(0), version.to_string(), String::new()));
    }
    // Among them a command of the first version.
    for argument in ["--help", "status"] {
        let (code, said, error) = hx(argument);
        assert_eq!((code, said.as_str()), (Some(2), ""), "{argument}");
        assert!(error.contains("no arguments"), "{error}");
    }
}
