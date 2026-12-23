use super::{Path, PathBuf, PromptError, merge_images, storage};

const MAX_ENTRIES: usize = 512;
const MAX_DEPTH: usize = 4;

pub(in crate::web_host_routes) struct Outputs {
    codex: Option<PathBuf>,
    private: Vec<PathBuf>,
    /// Files an earlier turn of the same process left behind.
    existing: Vec<PathBuf>,
}

impl Outputs {
    pub(in crate::web_host_routes) fn new(
        program: &str,
        codex: Option<PathBuf>,
        home: Option<&Path>,
    ) -> Self {
        // Persistent profiles and the user's home may contain unrelated turns.
        // Only explicit completion events may import files from those roots.
        let private = match (program, home) {
            ("agy" | "gemini", Some(root)) => vec![
                root.join(".gemini/antigravity/brain"),
                root.join(crate::t3_provider::AGY_DIR).join("brain"),
            ],
            ("codex", Some(root)) => vec![root.join("generated_images")],
            _ => Vec::new(),
        };
        Self { codex, private, existing: Vec::new() }
    }

    /// Import only files created after this call.
    pub(in crate::web_host_routes) fn ignoring_existing(mut self) -> Self {
        self.existing = self.discover().into_iter().map(|(path, _)| path).collect();
        self
    }

    fn discover(&self) -> Vec<(PathBuf, &Path)> {
        let mut found = Vec::new();
        for base in &self.private {
            let mut budget = MAX_ENTRIES;
            scan(base, base, MAX_DEPTH, &mut budget, &mut found);
        }
        found
    }

    pub(in crate::web_host_routes) fn merge(
        &self,
        reply: Result<String, PromptError>,
        images: &[PathBuf],
        state: Option<&Path>,
    ) -> Result<String, PromptError> {
        let Some(state) = state else { return reply };
        let mut discovered = self.discover();
        discovered.retain(|(path, _)| !self.existing.contains(path));
        let events = self.codex.iter().flat_map(|base| {
            images
                .iter()
                .map(move |src| (src.as_path(), base.as_path()))
        });
        let files = discovered
            .iter()
            .filter(|(src, _)| !images.contains(src) || self.codex.is_none())
            .map(|(src, base)| (src.as_path(), *base));
        merge_images(reply, events.chain(files), state)
    }
}

fn scan<'a>(
    base: &'a Path,
    dir: &Path,
    depth: usize,
    budget: &mut usize,
    found: &mut Vec<(PathBuf, &'a Path)>,
) {
    if depth == 0 || *budget == 0 || storage::verify_dir_no_reparse(dir).is_err() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            scan(base, &entry.path(), depth - 1, budget, found);
        } else if kind.is_file() {
            found.push((entry.path(), base));
        }
    }
}
