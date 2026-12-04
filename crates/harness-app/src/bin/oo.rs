//! `oo`: the command task agents run to list each other, ask one another,
//! reply, and ask the user for a helper agent (see `crates/oo-cli`). Built
//! with the app so packaging puts it beside the app binary, the folder the
//! app adds to each task agent's PATH.

fn main() {
    std::process::exit(oo_cli::run(
        std::env::args_os(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    ))
}
