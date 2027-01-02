//! Tries the language out: `cargo run -p metor-lang --features repl -- [FILE.py..]`.

use std::borrow::Cow;
use std::path::PathBuf;

use metor_lang::repl::{Reply, Session, is_incomplete};
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::validate::{ValidationContext, ValidationResult, Validator};
use rustyline::{Completer, Editor, Helper, Highlighter, Hinter};

const HELP: &str = "\
Type an expression to see its value and type, or any statement or definition.
An empty line ends a block. An entry that is refused or traps is not kept.

  :undo     forget the last entry
  :reset    forget every entry
  :source   print the entries that are kept
  :help     print this
  :quit     leave, as does Ctrl-D

A name like HEADER_LEN is a constant, which functions can use. Any other
variable is a local. Defining something again replaces it, and then the entries
that are kept run again with the new one. Files given on the command line can be
imported from by name, and are read again for each entry.";

#[derive(Completer, Helper, Highlighter, Hinter)]
struct ReplHelper;

impl Validator for ReplHelper {
    fn validate(&self, context: &mut ValidationContext<'_>) -> rustyline::Result<ValidationResult> {
        let text = context.input();
        Ok(if !text.starts_with(':') && is_incomplete(text) {
            ValidationResult::Incomplete
        } else {
            ValidationResult::Valid(None)
        })
    }
}

fn main() -> rustyline::Result<()> {
    let mut session = Session::default();
    let mut names = Vec::new();
    for path in std::env::args_os().skip(1).map(PathBuf::from) {
        names.push(
            path.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        );
        session.add_file(path);
    }
    if let Err(error) = session.check() {
        eprintln!("{error}");
        std::process::exit(1);
    }
    let files = match &names[..] {
        [] => Cow::from(""),
        names => format!(" You can import from {}.", names.join(", ")).into(),
    };
    println!("metor-lang. :help says what this can do.{files}");
    let mut editor = Editor::<ReplHelper, DefaultHistory>::new()?;
    editor.set_helper(Some(ReplHelper));
    loop {
        let text = match editor.readline(">>> ") {
            Ok(text) => text,
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => return Ok(()),
            Err(error) => return Err(error),
        };
        if text.trim().is_empty() {
            continue;
        }
        editor.add_history_entry(text.trim_end())?;
        match text.trim() {
            ":help" => println!("{HELP}"),
            ":quit" => return Ok(()),
            ":reset" => session.reset(),
            ":undo" => {
                if !session.undo() {
                    println!("there is nothing to undo");
                }
            }
            ":source" => println!("{}", session.source()),
            other if other.starts_with(':') => println!("no command is `{other}`; see :help"),
            _ => {
                let Reply { logs, result } = session.enter(&text);
                for line in logs {
                    println!("{line}");
                }
                match result {
                    Ok(Some(value)) => println!("{value}"),
                    Ok(None) => {}
                    Err(error) => println!("{error}"),
                }
            }
        }
    }
}
