//! The compilation's source registry: one shared entry per file, resolved from the `SourceId`
//! every span carries. Renderers look attribution up here, which is what lets a diagnostic
//! anchored in the prelude (or, later, a std module) report against that file's own text under
//! its own name instead of underlining unrelated user code.

use std::sync::Arc;

use crate::ast::SourceId;
use crate::preprocessor::PreprocessResult;

/// One file's identity and text. The preprocessed form is shared behind an `Arc` because the
/// entry is referenced from long-lived places (the failure carrier, renderers) while the map
/// itself may still grow.
#[derive(Debug, Clone)]
pub struct SourceEntry {
    /// Display name: the CLI path for the user file, `prelude` for the prelude, the module's
    /// registry path for std modules.
    pub name: String,
    /// The file's original text, indentation-transformed text, and the reverse offset map
    /// between them. Spans index the transformed text, so rendering maps back through this.
    pub preprocessed: Arc<PreprocessResult>,
}

/// Ordered registry of every source in a compilation. Ids are allocated by insertion order,
/// with id zero reserved as the unattributed sentinel (a `SourceEntry` never exists for it).
#[derive(Debug, Clone, Default)]
pub struct SourceMap {
    /// entries[i] owns SourceId(i + 1), keeping zero unattributed without a placeholder entry.
    entries: Vec<SourceEntry>,
}

impl SourceMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a source and return its id. The runner registers the prelude first and the user
    /// program second, so `SourceId::PRELUDE` and `SourceId::MAIN` hold by construction; the
    /// debug assertion in the callers documents that invariant where it is created.
    pub fn add(&mut self, name: impl Into<String>, preprocessed: Arc<PreprocessResult>) -> SourceId {
        self.entries.push(SourceEntry {
            name: name.into(),
            preprocessed,
        });
        // Length fits u16 by construction: a compilation registers a handful of files today. If
        // a future module tree overflows this, allocation should fail loudly at the import
        // resolver, not wrap here, so saturate to keep the cast sound and visibly wrong.
        SourceId(u16::try_from(self.entries.len()).unwrap_or(u16::MAX))
    }

    /// Resolve an id to its entry. Unattributed (zero) and unknown ids resolve to nothing, and
    /// renderers must fall back to a spanless message rather than picking a default file.
    pub fn get(&self, id: SourceId) -> Option<&SourceEntry> {
        if id.0 == 0 {
            return None;
        }
        self.entries.get(usize::from(id.0) - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::SourceId;

    fn entry(text: &str) -> Arc<PreprocessResult> {
        Arc::new(PreprocessResult {
            original: text.to_string(),
            transformed: text.to_string(),
            rev_offset_map: (0..=text.len()).map(Some).collect(),
        })
    }

    #[test]
    fn ids_allocate_in_order_and_zero_is_unattributed() {
        let mut map = SourceMap::new();
        let a = map.add("prelude", entry("let a = 1"));
        let b = map.add("main.ss", entry("let b = 2"));
        assert_eq!(a, SourceId::PRELUDE);
        assert_eq!(b, SourceId::MAIN);
        assert!(map.get(SourceId::UNATTRIBUTED).is_none());
        assert_eq!(
            map.get(a).map(|e| e.name.as_str()),
            Some("prelude"),
            "prelude id resolves to the prelude entry"
        );
        assert_eq!(map.get(b).map(|e| e.name.as_str()), Some("main.ss"));
        assert!(map.get(SourceId(99)).is_none(), "unknown ids resolve to nothing");
    }
}
