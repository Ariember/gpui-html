//! Single-window GPUI adapter. Each session owns one sleeping document thread.
pub use gpui_html_protocol::*;
mod budget;
mod images;
mod kit;
pub mod services;
mod session;
#[cfg(feature = "script-client")]
mod transport;
mod view;
mod worker;
pub use services::{ProjectRoot, ResourceResolver};
pub use session::*;
pub use view::HtmlView;
