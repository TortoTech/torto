//! Validated translation batches, keyed by source and model configuration.
//! API keys never participate in the persisted record.
use crate::plugins::{BlockTranslation, PluginSettings, TranslationBlockInput};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
const LIMIT: usize = 4 * 1024 * 1024;
static STORE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[derive(Serialize, Deserialize)]
struct Entry {
    input: String,
    text: String,
}
impl Entry {
    fn usable(&self) -> bool {
        // Older builds could turn "Hello." → "Hola." into the source word
        // plus one trailing space by treating both as numbered list labels.
        // Invalidate only this exact artifact, never equal names or acronyms.
        if self.text.trim().is_empty() {return false;}
        let Some(original)=self.text.strip_suffix(' ') else {return true;};
        let malformed=original.strip_suffix('.').is_some_and(|word|
            (2..=6).contains(&word.len()) && word.bytes().all(|c|c.is_ascii_alphabetic()));
        !malformed || self.input != blake3::hash(original.as_bytes()).to_hex().as_str()
    }
}
#[derive(Serialize, Deserialize)]
struct Stored {
    version: u8,
    entries: BTreeMap<String, Entry>,
}
pub struct TranslationCache {
    ticket: Option<crate::reading_cache::Ticket>,
    path: PathBuf,
    inputs: BTreeMap<String, (usize, Option<usize>, String)>,
    entries: BTreeMap<String, Entry>,
}
fn key(block: usize, segment: Option<usize>) -> String {
    format!(
        "{block}:{}",
        segment.map_or_else(|| "whole".into(), |s| s.to_string())
    )
}
pub fn configuration_key(settings: &PluginSettings) -> io::Result<String> {
    let provider = settings
        .providers
        .iter()
        .find(|p| p.id == settings.translation_provider);
    let bytes = serde_json::to_vec(&(
        crate::preferences::resolved_target(
            &settings.target_language,
            crate::preferences::AppLanguage::system_translation_target(),
        ),
        &settings.translation_provider,
        &settings.translation_model,
        &settings.translation_reasoning_effort,
        settings.expert_translation,
        provider.map(|p| (&p.base_url, &p.kind)),
    ))
    .map_err(io::Error::other)?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}
#[derive(Serialize)]
struct StoredRef<'a> {
    version: u8,
    entries: &'a BTreeMap<String, Entry>,
}
impl TranslationCache {
    pub fn open(
        book: &str,
        section: usize,
        settings: &PluginSettings,
        inputs: &[(TranslationBlockInput, rebook_publication::SourceRange)],
    ) -> io::Result<Self> {
        let root = crate::environment::paths()
            .ok_or_else(|| io::Error::other("Core environment unavailable"))?
            .cache;
        Self::open_at(
            &root,
            book,
            section,
            settings,
            inputs.iter().map(|(input, _)| input),
        )
    }
    pub fn open_text_inputs(
        book: &str,
        settings: &PluginSettings,
        inputs: &[TranslationBlockInput],
    ) -> io::Result<Self> {
        let root = crate::environment::paths()
            .ok_or_else(|| io::Error::other("Core environment unavailable"))?
            .cache;
        Self::open_at(&root, book, usize::MAX, settings, inputs.iter())
    }
    pub fn open_blocks(
        book: &str,
        section: usize,
        settings: &PluginSettings,
        inputs: &[TranslationBlockInput],
    ) -> io::Result<Self> {
        let root = crate::environment::paths()
            .ok_or_else(|| io::Error::other("Core environment unavailable"))?
            .cache;
        Self::open_at(&root, book, section, settings, inputs.iter())
    }
    fn open_at<'a>(
        root: &Path,
        book: &str,
        section: usize,
        settings: &PluginSettings,
        inputs: impl Iterator<Item = &'a TranslationBlockInput>,
    ) -> io::Result<Self> {
        let inputs = inputs
            .map(|input| {
                (
                    key(input.block_index, input.segment_index),
                    (
                        input.block_index,
                        input.segment_index,
                        blake3::hash(input.text.as_bytes()).to_hex().to_string(),
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let identity =
            serde_json::to_vec(&(1u8, book, section, configuration_key(settings)?))
                .map_err(io::Error::other)?;
        let ticket = crate::reading_cache::current();
        let name = format!("{}.json", blake3::hash(&identity).to_hex());
        let legacy = ticket.as_ref().map_or(root, |t| t.paths().cache_dir())
            .join("translations/v1")
            .join(crate::persistence::safe_book_id(book))
            .join(&name);
        let toc = section == usize::MAX;
        let path = match &ticket {
            Some(t) if toc => t.retained_path("toc", &name),
            Some(t) => t.path("body", &name),
            None => legacy.clone(),
        };
        // The original TOC cache is still valid after resetting the body.
        let read = if ticket.as_ref().is_some_and(|t| toc || t.legacy()) && !path.exists() {
            &legacy
        } else {
            &path
        };
        let mut entries = BTreeMap::new();
        if let Ok(file) = fs::File::open(read) {
            let mut bytes = Vec::new();
            if file.take(LIMIT as u64 + 1).read_to_end(&mut bytes).is_ok() && bytes.len() <= LIMIT {
                if let Ok(stored) = serde_json::from_slice::<Stored>(&bytes)
                    && stored.version == 1
                    && stored.entries.len() <= 4096
                {
                    entries = stored
                        .entries
                        .into_iter()
                        .filter(|(key, entry)| {
                            inputs
                                .get(key)
                                .is_some_and(|(_, _, input)| *input == entry.input)
                        })
                        .collect();
                }
            }
        }
        Ok(Self {
            ticket, path,
            inputs,
            entries,
        })
    }
    pub fn load(&self) -> Vec<BlockTranslation> {
        if self.ticket.as_ref().is_some_and(|t| !t.valid()){return Vec::new()}
        self.entries
            .iter()
            .filter(|(_,entry)|entry.usable())
            .filter_map(|(key, entry)| {
                self.inputs
                    .get(key)
                    .map(|(block, segment, _)| BlockTranslation {
                        block_index: *block,
                        segment_index: *segment,
                        text: entry.text.clone(),
                    })
            })
            .collect()
    }
    pub fn store(&mut self, batch: &[BlockTranslation]) -> io::Result<()> {
        // Independently prepared visible/prefetch batches may share this file.
        // Merge under a short write lock; never retain it across a model request.
        let _guard=STORE_LOCK.lock().map_err(|_|io::Error::other("Translation cache lock poisoned"))?;
        if let Ok(file)=fs::File::open(&self.path) {
            let mut bytes=Vec::new();
            if file.take(LIMIT as u64+1).read_to_end(&mut bytes).is_ok()&&bytes.len()<=LIMIT {
                if let Ok(stored)=serde_json::from_slice::<Stored>(&bytes)
                    &&stored.version==1&&stored.entries.len()<=4096 {
                    for (key,entry) in stored.entries {
                        if self.inputs.get(&key).is_some_and(|(_,_,input)|*input==entry.input){self.entries.insert(key,entry);}
                    }
                }
            }
        }
        for translated in batch {
            let key = key(translated.block_index, translated.segment_index);
            if let Some((_, _, input)) = self.inputs.get(&key) {
                self.entries.insert(
                    key,
                    Entry {
                        input: input.clone(),
                        text: translated.text.clone(),
                    },
                );
            }
        }
        let mut retained = self
            .entries
            .values()
            .map(|entry| entry.input.len() + entry.text.len())
            .sum::<usize>();
        while self.entries.len() > 4096 || retained > LIMIT / 2 {
            let Some(first) = self.entries.keys().next().cloned() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&first) {
                retained -= entry.input.len() + entry.text.len();
            }
        }
        let bytes = serde_json::to_vec(&StoredRef {
            version: 1,
            entries: &self.entries,
        })
        .map_err(io::Error::other)?;
        if bytes.len() > LIMIT || self.entries.len() > 4096 {
            return Ok(());
        }
        let write = || crate::persistence::write_bytes_atomic(&self.path, &bytes);
        match &self.ticket {Some(t)=>t.publish(write),None=>write()}?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_batches_merge_their_durable_results_instead_of_overwriting(){
        let root=std::env::temp_dir().join(format!("torto-translation-concurrent-{}",uuid::Uuid::new_v4()));
        let settings=PluginSettings::default();
        let inputs=[TranslationBlockInput{block_index:0,segment_index:None,text:"First".into()},TranslationBlockInput{block_index:1,segment_index:None,text:"Second".into()}];
        let mut first=TranslationCache::open_at(&root,"book",0,&settings,inputs.iter()).unwrap();
        let mut second=TranslationCache::open_at(&root,"book",0,&settings,inputs.iter()).unwrap();
        first.store(&[BlockTranslation{block_index:0,segment_index:None,text:"第一".into()}]).unwrap();
        second.store(&[BlockTranslation{block_index:1,segment_index:None,text:"第二".into()}]).unwrap();
        let loaded=TranslationCache::open_at(&root,"book",0,&settings,inputs.iter()).unwrap().load();
        assert_eq!(loaded.len(),2);assert_eq!(loaded[0].text,"第一");assert_eq!(loaded[1].text,"第二");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn only_reject_corrupt_list_marker_artifacts() {
        let stored=|text:&str|Entry{input:blake3::hash(b"Hello.").to_hex().to_string(),text:text.into()};
        assert!(!stored("Hello. ").usable());
        assert!(!stored("").usable());
        assert!(stored("Hello.").usable());
        assert!(stored("Hola. ").usable());
    }

    #[test]
    fn aliases_share_entries_but_different_scripts_and_regions_do_not() {
        let key = |language: &str| {
            let mut settings = PluginSettings::default();
            settings.target_language = language.into();
            configuration_key(&settings).unwrap()
        };
        assert_eq!(key("es"), key("Español"));
        assert_eq!(key("ja"), key("日本語"));
        assert_ne!(key("es"), key("de"));
        assert_ne!(key("pt-PT"), key("pt-BR"));
        assert_ne!(key("zh-CN"), key("zh-Hant"));
        assert_eq!(
            key("system"),
            key(crate::preferences::AppLanguage::system_translation_target())
        );
    }

    #[test]
    fn restart_reuses_only_matching_source_language_and_model() {
        let root =
            std::env::temp_dir().join(format!("torto-translations-{}", uuid::Uuid::new_v4()));
        let mut settings = PluginSettings::default();
        settings.target_language = "简体中文".into();
        settings.translation_model = "model-a".into();
        let input = TranslationBlockInput {
            block_index: 2,
            segment_index: None,
            text: "Source paragraph".into(),
        };
        let mut cache =
            TranslationCache::open_at(&root, "book", 0, &settings, std::iter::once(&input))
                .unwrap();
        cache
            .store(&[BlockTranslation {
                block_index: 2,
                segment_index: None,
                text: "已翻译".into(),
            }])
            .unwrap();
        let restored =
            TranslationCache::open_at(&root, "book", 0, &settings, std::iter::once(&input))
                .unwrap();
        assert_eq!(restored.load()[0].text, "已翻译");
        settings.target_language = "English".into();
        assert!(
            TranslationCache::open_at(&root, "book", 0, &settings, std::iter::once(&input))
                .unwrap()
                .load()
                .is_empty()
        );
        settings.target_language = "简体中文".into();
        settings.translation_model = "model-b".into();
        assert!(
            TranslationCache::open_at(&root, "book", 0, &settings, std::iter::once(&input))
                .unwrap()
                .load()
                .is_empty()
        );
        settings.translation_model = "model-a".into();
        let changed = TranslationBlockInput {
            text: "Changed source".into(),
            ..input.clone()
        };
        assert!(
            TranslationCache::open_at(&root, "book", 0, &settings, std::iter::once(&changed))
                .unwrap()
                .load()
                .is_empty()
        );
        fs::write(&cache.path, b"corrupt cache").unwrap();
        assert!(
            TranslationCache::open_at(&root, "book", 0, &settings, std::iter::once(&input))
                .unwrap()
                .load()
                .is_empty()
        );
        fs::remove_dir_all(root).unwrap();
    }
}
