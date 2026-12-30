//! Single-window GPUI adapter. Each session owns one sleeping document thread.
pub use gpui_html_protocol::*;
mod budget;
mod find;
mod images;
mod kit;
mod resources;
pub mod services;
mod session;
mod thumbnail;
#[cfg(feature = "script-client")]
mod transport;
mod view;
mod worker;
pub use services::{ProjectRoot, ResourceResolver};
pub use session::*;
pub use view::HtmlView;
