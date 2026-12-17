//! The Tools tab: files into other formats.

pub mod choose;
pub mod convert;
pub mod documents;
pub mod libre;
pub mod media;
pub mod office;
pub mod pages;
pub mod panel;
pub mod pdf;


/// News from the background, file drops.
#[derive(Debug)]
pub enum News {
    /// Files are being dragged over the island.
    DragIn,
    /// Files to convert.
    Files(Vec<String>),
    /// How far job number `job` is (0..=1).
    Progress { job: u64, part: f32 },
    Converted { job: u64, outcome: convert::Outcome },
}
