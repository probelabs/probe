//! Shared by the CLI and its renderers. A closed pipe is only special when
//! writing stdout. Errors from files, sockets or stderr keep their own handling.
use std::io::{self, Write};

pub(crate) fn emit(args: std::fmt::Arguments<'_>, newline: bool) {
    let Some(on_error) = probe_code::CLI_STDOUT_ERROR.get() else {
        if newline {
            std::println!("{args}");
        } else {
            std::print!("{args}");
        }
        return;
    };
    let mut out = io::stdout();
    let result = if newline {
        writeln!(out, "{args}")
    } else {
        out.write_fmt(args)
    };
    if let Err(err) = result {
        on_error(err);
    }
}

macro_rules! print {
    ($($arg:tt)*) => {
        $crate::cli_stdout::emit(format_args!($($arg)*), false)
    };
}

macro_rules! println {
    () => {
        $crate::cli_stdout::emit(format_args!(""), true)
    };
    ($($arg:tt)*) => {
        $crate::cli_stdout::emit(format_args!($($arg)*), true)
    };
}
