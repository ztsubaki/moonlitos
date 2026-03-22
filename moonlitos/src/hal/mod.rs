mod fw;

use log::warn;

pub use fw::console_putchar;
pub fn shutdown() -> ! {
    warn!("The system will be shuting down");
    fw::shutdown()
}
