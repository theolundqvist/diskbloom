use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Entry {
    pub id: u32,
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub modified: u64,
    pub errors: u64,
    pub children: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Query {
    pub id: u32,
    pub offset: usize,
    pub limit: usize,
    pub depth: usize,
    pub sort: String,
    pub search: String,
}

impl Query {
    pub fn valid(&self) -> bool {
        (1..=500).contains(&self.limit)
            && (1..=6).contains(&self.depth)
            && self.offset <= u32::MAX as usize
            && matches!(
                self.sort.strip_prefix('-').unwrap_or(&self.sort),
                "size" | "name" | "modified" | "files"
            )
    }
}

impl Default for Query {
    fn default() -> Self {
        Self {
            id: 0,
            offset: 0,
            limit: 150,
            depth: 4,
            sort: "size".into(),
            search: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct View {
    pub current: Entry,
    pub ancestors: Vec<Entry>,
    pub items: Vec<Entry>,
    pub total: usize,
    pub chart: Vec<Entry>,
    pub scanning: bool,
    pub scanned: u64,
    pub capacity: u64,
    pub available: u64,
    pub elapsed_ms: u64,
    pub started_at: u64,
    pub indexed_from: String,
}
