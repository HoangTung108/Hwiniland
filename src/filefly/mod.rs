//! File Fly integration. No background network service is started implicitly.
pub mod panel;
pub mod drop;

#[derive(Debug)]
pub enum News {
    Over { x: i32, y: i32, convert: bool },
    Left,
    Dropped { files: Vec<String>, x: i32, y: i32, convert: bool },
}
