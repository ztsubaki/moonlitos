use crate::hal;
use core::fmt::{self, Write};
use log::{Level, Metadata, Record, debug, error, info, trace, warn};

struct LogWriter;
struct OsLogger;

static LOGGER: OsLogger = OsLogger;

impl fmt::Write for LogWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.as_bytes() {
            hal::console_putchar(*byte);
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::utils::log::_print(core::format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! println {
    () => {
        $crate::utils::log::_print(core::format_args!("\n"))
    };
    ($fmt:expr) => {
        $crate::utils::log::_print(core::format_args!(core::concat!($fmt, "\n")))
    };
    ($fmt:expr, $($arg:tt)*) => {
        $crate::utils::log::_print(core::format_args!(core::concat!($fmt, "\n"), $($arg)*))
    };
}
impl log::Log for OsLogger {
    fn enabled(&self, _metadata: &Metadata) -> bool {
        true
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            match record.level() {
                Level::Error => {
                    print!("\x1b[31m[ERROR]");
                }
                Level::Warn => {
                    print!("\x1b[33m[WARN] ");
                }
                Level::Info => {
                    print!("[INFO] ");
                }
                Level::Debug => {
                    print!("\x1b[96m[DEBUG]");
                }
                Level::Trace => {
                    print!("\x1b[90m[TRACE]");
                }
            }
            print!(
                "[{}] {}",
                record.module_path().unwrap_or("unknown"),
                record.args()
            );
            println!("\x1b[0m"); // Reset text color
        }
    }

    fn flush(&self) {}
}

pub fn init_logger() {
    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    print!(
"\x1b[33m  __  __                      \x1b[92m _ \x1b[93m _ \x1b[94m _  \x1b[95m   ____ \x1b[96m   _____ \x1b[0m
 \x1b[33m|  \\/  |                     \x1b[92m| |\x1b[93m(_)\x1b[94m| | \x1b[95m  / __ \\ \x1b[96m / ____|\x1b[0m
 \x1b[33m| \\  / |\x1b[32m  ___ \x1b[36m   ___   \x1b[91m_ __  \x1b[92m| |\x1b[93m _ \x1b[94m| |_\x1b[95m | |  | |\x1b[96m| (___ \x1b[0m 
 \x1b[33m| |\\/| |\x1b[32m / _ \\\x1b[36m  / _ \\\x1b[91m | '_ \\\x1b[92m | |\x1b[93m| |\x1b[94m| __|\x1b[95m| |  | |\x1b[96m \\___ \\ \x1b[0m
 \x1b[33m| |  | |\x1b[32m| (_) |\x1b[36m| (_) |\x1b[91m| | | |\x1b[92m| |\x1b[93m| |\x1b[94m| |_ \x1b[95m| |__| |\x1b[96m ____) |\x1b[0m
 \x1b[33m|_|  |_|\x1b[32m \\___/\x1b[36m  \\___/\x1b[91m |_| |_|\x1b[92m|_|\x1b[93m|_|\x1b[94m \\__|\x1b[95m \\____/\x1b[96m |_____/\x1b[0m \n");
    println!();
    trace!("This is a trace message.");
    debug!("This is a debug message.");
    info!("This is an info message.");
    warn!("This is a warning message.");
    error!("This is an error message.");
    println!();
}

pub fn _print(args: fmt::Arguments) {
    let mut log_writer = LogWriter;
    let _ = log_writer.write_fmt(args);
}
