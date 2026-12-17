//! Offline development mode. No network or installer execution.
use crate::events::EventSender;
#[derive(Clone, Debug, PartialEq)]
pub struct Offer { pub version: String }
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Status { #[default] Unknown, Looking, Latest, Ready(Offer), Trouble }
#[derive(Debug, PartialEq)]
pub enum Finished { New, Not }
pub fn sync(_: bool, _: &EventSender) {}
pub fn status() -> Status { Status::Unknown }
pub fn check_now() {}
pub fn ask_install() {}
pub fn note(_: Status) -> bool { false }
pub fn install() -> Result<(), String> { Err("Automatic updates are disabled".into()) }
pub fn finish() -> Option<Finished> { None }
