mod apply;
pub mod plan;
pub mod templates;

use std::path::PathBuf;

pub use apply::run;

pub struct Options {
    pub package: Option<String>,
    pub name: String,
    pub dry_run: bool,
    pub manifest_path: Option<PathBuf>,
}
