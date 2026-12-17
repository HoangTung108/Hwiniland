//! Standalone mode: no package registration or certificate changes.
use std::path::Path;
use windows::core::{Error, HRESULT, Result};
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome { Done, Declined, Failed(String) }
pub fn belonging(program: &[u8], _: bool) -> std::result::Result<Vec<u8>, String> { Ok(program.to_vec()) }
pub fn trust(_: bool) -> Result<()> { Err(Error::new(HRESULT(0x80004001u32 as i32), "Package identity is not configured")) }
pub fn register(_: &Path, _: bool) -> Outcome { Outcome::Failed("Package identity is not configured".into()) }
pub fn refresh(_: &Path) {}
pub fn unregister() {}
