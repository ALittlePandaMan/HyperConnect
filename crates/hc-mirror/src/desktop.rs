//! Data sent by the verified phone for the recent apps dock.
#[derive(PartialEq, Eq, Clone)]
pub struct Badge {
    pub edge: u32,
    pub bgra: Vec<u8>,
}
#[derive(PartialEq, Eq, Clone)]
pub struct Entry {
    pub name: String,
    pub enabled: bool,
    pub icon: Option<Badge>,
}
#[derive(PartialEq, Eq, Clone)]
pub struct Dock {
    pub phone: String,
    pub entries: Vec<Entry>,
}
