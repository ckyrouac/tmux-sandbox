mod cmd;
mod config;
mod name;
mod sandbox;

use std::env;
use std::process;

const USAGE: &str = "\
Usage:
  tmux-sandbox [<name>]              Create or resume a sandbox
  tmux-sandbox add <name>            Add project(s) to an existing sandbox
  tmux-sandbox pull <name>           Download, review + pull changes
  tmux-sandbox delete <name>         Tear down sandbox and tmux session
  tmux-sandbox delete <name> --purge Delete sandbox and purge saved session state
  tmux-sandbox save <name>           Save Claude session state from a running sandbox
  tmux-sandbox saveall               Save Claude session state for all running sandboxes
  tmux-sandbox recreate <name>       Delete + recreate, preserving Claude session
  tmux-sandbox list                  List existing sandboxes
  tmux-sandbox completions <shell>   Print shell completion script (bash, zsh, fish)

Options:
  -h, --help                          Show this help message";

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();

    let result = match args.first().map(|s| s.as_str()) {
        Some("-h") | Some("--help") => {
            println!("{}", USAGE);
            process::exit(0);
        }
        // Internal hook used by the shell completion scripts to enumerate sandboxes.
        Some("--complete-sandboxes") => {
            cmd::completions::print_sandbox_names();
            process::exit(0);
        }
        Some("add") => cmd::add::cmd_add(&args[1..]),
        Some("pull") => cmd::pull::cmd_pull(&args[1..]),
        Some("delete") => cmd::delete::cmd_delete(&args[1..]),
        Some("save") => cmd::save::cmd_save(&args[1..]),
        Some("saveall") => cmd::saveall::cmd_saveall(),
        Some("recreate") => cmd::recreate::cmd_recreate(&args[1..]),
        Some("list") => cmd::list::cmd_list(),
        Some("completions") => cmd::completions::cmd_completions(&args[1..]),
        _ => cmd::create::cmd_create(&args),
    };

    if let Err(e) = result {
        eprintln!("Error: {}", e);
        process::exit(1);
    }
}
