use chrono::DateTime;
use chrono::Utc;
use codex_protocol::openai_models::ModelInfo;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::Serializer;
use serde::de::Error as _;
use serde::ser::Error as _;
use serde::ser::SerializeSeq;
use serde_json::Map;
use serde_json::Value;
use std::collections::HashMap;
use std::io;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::Duration;
use tokio::fs;
use tracing::error;

/// Manages loading and saving of models cache to disk.
#[derive(Debug)]
pub(crate) struct ModelsCacheManager {
    cache_path: PathBuf,
    cache_ttl: Duration,
}

impl ModelsCacheManager {
    /// Create a new cache manager with the given path and TTL.
    pub(crate) fn new(cache_path: PathBuf, cache_ttl: Duration) -> Self {
        Self {
            cache_path,
            cache_ttl,
        }
    }

    /// Attempt to load a fresh cache entry. Returns `None` if the cache doesn't exist or is stale.
    pub(crate) async fn load_fresh(&self, expected_version: &str) -> Option<ModelsCache> {
        let cache = self.load_compatible(expected_version).await?;
        if !cache.is_fresh(self.cache_ttl) {
            return None;
        }
        Some(cache)
    }

    /// Attempt to load a cache entry with a compatible client version, ignoring TTL staleness.
    pub(crate) async fn load_compatible(&self, expected_version: &str) -> Option<ModelsCache> {
        let cache = match self.load().await {
            Ok(cache) => cache?,
            Err(err) => {
                error!("failed to load models cache: {err}");
                return None;
            }
        };
        if cache.client_version.as_deref() != Some(expected_version) {
            return None;
        }
        Some(cache)
    }

    /// Persist the cache to disk, creating parent directories as needed.
    pub(crate) async fn persist_cache(
        &self,
        models: &[ModelInfo],
        etag: Option<String>,
        client_version: String,
    ) {
        let cache = ModelsCache {
            fetched_at: Utc::now(),
            etag,
            client_version: Some(client_version),
            models: models.to_vec(),
        };
        if let Err(err) = self.save_internal(&cache).await {
            error!("failed to write models cache: {err}");
        }
    }

    /// Renew a matching entry after half its TTL has elapsed.
    pub(crate) async fn renew_cache_ttl(
        &self,
        etag: &str,
        expected_version: &str,
    ) -> io::Result<()> {
        let mut cache = match self.load().await? {
            Some(cache) => cache,
            None => return Err(io::Error::new(ErrorKind::NotFound, "cache not found")),
        };
        if cache.etag.as_deref() != Some(etag)
            || cache.client_version.as_deref() != Some(expected_version)
            || cache.is_fresh(self.cache_ttl / 2)
        {
            return Ok(());
        }
        cache.fetched_at = Utc::now();
        self.save_internal(&cache).await
    }

    async fn load(&self) -> io::Result<Option<ModelsCache>> {
        match fs::read(&self.cache_path).await {
            Ok(contents) => {
                let cache = serde_json::from_slice(&contents)
                    .map_err(|err| io::Error::new(ErrorKind::InvalidData, err.to_string()))?;
                Ok(Some(cache))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    async fn save_internal(&self, cache: &ModelsCache) -> io::Result<()> {
        if let Some(parent) = self.cache_path.parent() {
            fs::create_dir_all(parent).await?;
        }
        let json = serde_json::to_vec_pretty(cache)
            .map_err(|err| io::Error::new(ErrorKind::InvalidData, err.to_string()))?;
        fs::write(&self.cache_path, json).await
    }

    #[cfg(test)]
    /// Set the cache TTL.
    pub(crate) fn set_ttl(&mut self, ttl: Duration) {
        self.cache_ttl = ttl;
    }

    #[cfg(test)]
    /// Manipulate cache file for testing. Allows setting a custom fetched_at timestamp.
    pub(crate) async fn manipulate_cache_for_test<F>(&self, f: F) -> io::Result<()>
    where
        F: FnOnce(&mut DateTime<Utc>),
    {
        let mut cache = match self.load().await? {
            Some(cache) => cache,
            None => return Err(io::Error::new(ErrorKind::NotFound, "cache not found")),
        };
        f(&mut cache.fetched_at);
        self.save_internal(&cache).await
    }

    #[cfg(test)]
    /// Mutate the full cache contents for testing.
    pub(crate) async fn mutate_cache_for_test<F>(&self, f: F) -> io::Result<()>
    where
        F: FnOnce(&mut ModelsCache),
    {
        let mut cache = match self.load().await? {
            Some(cache) => cache,
            None => return Err(io::Error::new(ErrorKind::NotFound, "cache not found")),
        };
        f(&mut cache);
        self.save_internal(&cache).await
    }
}

/// Serialized snapshot of models and metadata cached on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ModelsCache {
    pub(crate) fetched_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) client_version: Option<String>,
    #[serde(
        serialize_with = "serialize_models",
        deserialize_with = "deserialize_models"
    )]
    pub(crate) models: Vec<ModelInfo>,
}

impl ModelsCache {
    /// Returns `true` when the cache entry has not exceeded the configured TTL.
    fn is_fresh(&self, ttl: Duration) -> bool {
        if ttl.is_zero() {
            return false;
        }
        let Ok(ttl_duration) = chrono::Duration::from_std(ttl) else {
            return false;
        };
        let age = Utc::now().signed_duration_since(self.fetched_at);
        age <= ttl_duration
    }
}

fn instructions_template(model: &ModelInfo) -> Option<&str> {
    model
        .model_messages
        .as_ref()?
        .instructions_template
        .as_deref()
}

fn serialize_models<S>(models: &[ModelInfo], serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let mut first_template_indices = HashMap::new();
    let mut sequence = serializer.serialize_seq(Some(models.len()))?;
    for (index, model) in models.iter().enumerate() {
        let mut record = serde_json::to_value(model).map_err(S::Error::custom)?;
        if let Some(template) = instructions_template(model) {
            // A distinct base is still used if an overlay clears the template.
            if model.base_instructions == template {
                record
                    .as_object_mut()
                    .expect("ModelInfo serializes as an object")
                    .remove("base_instructions");
            }
            let first = *first_template_indices.entry(template).or_insert(index);
            if first != index {
                record["model_messages"]["instructions_template"] = Value::from(first);
            }
        }
        sequence.serialize_element(&record)?;
    }
    sequence.end()
}

fn deserialize_models<'de, D>(deserializer: D) -> Result<Vec<ModelInfo>, D::Error>
where
    D: Deserializer<'de>,
{
    let records = Vec::<Map<String, Value>>::deserialize(deserializer)?;
    let mut models = Vec::with_capacity(records.len());
    for mut record in records {
        let needs_base = !record.contains_key("base_instructions");
        if let Some(template) = record
            .get_mut("model_messages")
            .and_then(|messages| messages.get_mut("instructions_template"))
        {
            // Disk-only integer references point to an earlier record's template.
            if let Value::Number(reference) = template {
                let text = reference
                    .as_u64()
                    .and_then(|index| usize::try_from(index).ok())
                    .and_then(|index| models.get(index))
                    .and_then(instructions_template)
                    .ok_or_else(|| {
                        D::Error::custom(format!(
                            "invalid instruction template reference {reference}"
                        ))
                    })?;
                *template = Value::String(text.to_owned());
            }
            if needs_base && template.is_string() {
                let base = template.clone();
                record.insert("base_instructions".to_string(), base);
            }
        }
        models.push(ModelInfo::deserialize(Value::Object(record)).map_err(D::Error::custom)?);
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models_manager::model_info::model_info_from_slug;
    use codex_protocol::openai_models::InputModality;
    use codex_protocol::openai_models::ModelInstructionsVariables;
    use codex_protocol::openai_models::ModelMessages;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[tokio::test]
    async fn legacy_cache_renews_as_indented_json_without_changing_models() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("models_cache.json");
        let manager = ModelsCacheManager::new(path.clone(), Duration::from_secs(300));

        let template = "Shared instructions\n# Personality\n{{ personality }}\n".repeat(256);
        let mut canonical = model_info_from_slug("canonical", true);
        canonical.input_modalities.push(InputModality::Audio);
        canonical.default_reasoning_level = None;
        canonical.base_instructions = template.clone();
        canonical.model_messages = Some(ModelMessages {
            instructions_template: Some(template.clone()),
            instructions_variables: Some(ModelInstructionsVariables {
                personality_default: Some("default".to_string()),
                personality_friendly: None,
                personality_pragmatic: None,
            }),
        });
        let different_base = ModelInfo {
            slug: "different-base".to_string(),
            base_instructions: "Separate fallback for overlays".to_string(),
            ..canonical.clone()
        };
        let base_only = ModelInfo {
            base_instructions: "Legacy instructions".to_string(),
            ..model_info_from_slug("base-only", false)
        };
        let old_cache = ModelsCache {
            fetched_at: Utc::now() - chrono::Duration::seconds(210),
            etag: Some("etag".to_string()),
            client_version: Some("1.2.3".to_string()),
            models: vec![canonical, different_base, base_only],
        };
        let mut legacy = json!({
            "fetched_at": old_cache.fetched_at,
            "etag": old_cache.etag,
            "client_version": old_cache.client_version,
            "models": old_cache.models,
        });
        legacy["models"][0]["default_reasoning_level"] = json!("persistent");
        legacy["models"][0]["supported_reasoning_levels"]
            .as_array_mut()
            .unwrap()
            .push(json!({"effort": "persistent", "description": "long-running"}));
        let legacy = serde_json::to_vec_pretty(&legacy)?;
        fs::write(&path, &legacy).await?;
        assert_eq!(manager.load_fresh("1.2.3").await.as_ref(), Some(&old_cache));

        manager.renew_cache_ttl("etag", "1.2.3").await?;
        let formatted = fs::read_to_string(&path).await?;
        assert!(formatted.lines().any(|line| line == "  \"models\": ["));
        assert!(formatted.len() < legacy.len() / 2);
        let records: Value = serde_json::from_str(&formatted)?;
        let models = records["models"].as_array().expect("models array");
        assert!(models[0].get("base_instructions").is_none());
        assert_eq!(
            models[0]["model_messages"]["instructions_template"],
            template
        );
        assert_eq!(
            models[1]["model_messages"]["instructions_template"],
            json!(0)
        );
        assert_eq!(
            models[1]["base_instructions"],
            "Separate fallback for overlays"
        );
        assert_eq!(models[2]["base_instructions"], "Legacy instructions");

        let renewed = manager.load_fresh("1.2.3").await.expect("renewed cache");
        assert!(renewed.fetched_at > old_cache.fetched_at);
        assert_eq!(
            renewed,
            ModelsCache {
                fetched_at: renewed.fetched_at,
                ..old_cache
            }
        );
        Ok(())
    }

    #[test]
    fn bundled_profiles_survive_compact_cache_hydration() {
        let cache = ModelsCache {
            fetched_at: Utc::now(),
            etag: None,
            client_version: None,
            models: crate::models_manager::model_presets::bundled_models().to_vec(),
        };
        let bytes = serde_json::to_vec(&cache).unwrap();
        assert_eq!(
            serde_json::from_slice::<ModelsCache>(&bytes).unwrap(),
            cache
        );
    }

    #[test]
    fn invalid_template_reference_does_not_fall_back_to_base() {
        let mut model = serde_json::to_value(model_info_from_slug("model", true)).unwrap();
        model["model_messages"] = json!({"instructions_template": 0});
        let cache = json!({"fetched_at": Utc::now(), "models": [model]});
        let error = serde_json::from_value::<ModelsCache>(cache).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("invalid instruction template reference 0"),
            "{error}"
        );
    }
}
