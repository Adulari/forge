use super::args::{Cli, Command};
use super::try_parse_cli;

/// Not a stack fix: `Command` is small. The debug-build stack cost is the frame of the derived
/// `augment_subcommands`, so this bound only guards against a variant growing by value.
#[test]
fn the_parsed_command_tree_stays_small_by_value() {
    assert!(
        std::mem::size_of::<Cli>() <= 512,
        "Cli is {}",
        std::mem::size_of::<Cli>()
    );
    assert!(
        std::mem::size_of::<Command>() <= 512,
        "Command is {}",
        std::mem::size_of::<Command>()
    );
}

#[test]
fn representative_command_lines_parse_on_the_main_stack_size() {
    for args in [
        vec!["forge", "run", "hi"],
        vec!["forge", "serve", "--port", "9"],
        vec!["forge", "bench", "--help"],
        vec!["forge", "mcp", "list"],
    ] {
        match try_parse_cli(args.clone()) {
            Ok(_) => {}
            Err(e) => assert!(
                e.kind() == clap::error::ErrorKind::DisplayHelp,
                "{args:?}: {e}"
            ),
        }
    }
}
