//! The activities that are drawn as web pages: their bundles and the document each runs in
//! (`bundle`, `srcdoc`), the pages the client loads to host one or to play a chat's YouTube video
//! (`shell`), and the checks on what a bundle asks of the client (`bridge`, `export`). Pure: text
//! and values in, text and values out.

pub mod bridge;
pub mod bundle;
pub mod export;
pub mod shell;
pub mod srcdoc;

pub use bridge::*;
pub use bundle::*;
pub use export::*;
pub use shell::*;
pub use srcdoc::*;

#[cfg(test)]
mod test_files;
