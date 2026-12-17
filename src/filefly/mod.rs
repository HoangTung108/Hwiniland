//! File Fly integration. No background network service is started implicitly.
pub mod panel;
pub mod drop;
pub mod vault;

#[derive(Debug)]
pub enum News {
    Over { x: i32, y: i32, convert: bool },
    Left,
    VaultDone(bool),
    Dropped { files: Vec<String>, x: i32, y: i32, convert: bool },
}
