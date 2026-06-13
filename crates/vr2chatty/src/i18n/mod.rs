use fluent::{FluentArgs, FluentBundle, FluentResource};
use log::{info, warn};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use unic_langid::LanguageIdentifier;
use unic_langid_macros::langid;

/// Errors that may occur when loading localization bundles.
#[derive(Debug)]
pub enum I18nError {
    /// The i18n directory does not exist or is not readable.
    DirNotFound(std::io::Error),
    /// A `.ftl` file could not be read.
    FileRead {
        path: String,
        source: std::io::Error,
    },
    /// A `.ftl` file contains invalid Fluent syntax or could not be added to the bundle.
    ParseError { path: String, message: String },
    /// No `.ftl` files were found in the i18n directory.
    NoLocalesFound,
}

/// Holds all loaded locale bundles and provides key lookups with
/// fallback to the `en-US` default.
pub struct Localization {
    bundles: HashMap<String, FluentBundle<FluentResource>>,
    /// Keys defined in the `en-US` bundle (the canonical key set).
    en_us_keys: Vec<String>,
    current_locale: String,
    fallback_locale: String,
}

impl Localization {
    /// Load all `.ftl` files from `i18n_dir`.
    ///
    /// The `en-US.ftl` file MUST exist; it defines the canonical key set
    /// and serves as the fallback locale. Every other `.ftl` file is
    /// validated against the `en-US` key set — missing keys emit warnings
    /// but do not prevent loading.
    pub fn load(i18n_dir: &Path) -> Result<Self, I18nError> {
        let entries = fs::read_dir(i18n_dir).map_err(I18nError::DirNotFound)?;

        let mut bundles: HashMap<String, FluentBundle<FluentResource>> = HashMap::new();
        let mut en_us_keys: Vec<String> = Vec::new();

        for entry in entries {
            let entry = entry.map_err(|e| I18nError::DirNotFound(e))?;
            let path = entry.path();

            if path.extension().map_or(true, |ext| ext != "ftl") {
                continue;
            }

            let locale = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_string();

            let ftl_source = fs::read_to_string(&path).map_err(|e| I18nError::FileRead {
                path: path.display().to_string(),
                source: e,
            })?;

            // Extract keys by parsing the FTL source for lines like `key = value`.
            let keys: Vec<String> = ftl_source
                .lines()
                .filter_map(|line| {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with('#') {
                        return None;
                    }
                    trimmed
                        .split_once('=')
                        .map(|(key, _)| key.trim().to_string())
                })
                .collect();

            if locale == "en-US" {
                en_us_keys = keys.clone();
            }

            let lang_id: LanguageIdentifier = locale.parse().unwrap_or_else(|_| langid!("en-US"));

            let mut bundle = FluentBundle::new(vec![lang_id]);
            let resource = FluentResource::try_new(ftl_source).map_err(|(_, errors)| {
                I18nError::ParseError {
                    path: path.display().to_string(),
                    message: format!("{:?}", errors),
                }
            })?;

            bundle
                .add_resource(resource)
                .map_err(|errors| I18nError::ParseError {
                    path: path.display().to_string(),
                    message: format!("{:?}", errors),
                })?;

            info!("Loaded locale: {}", locale);
            bundles.insert(locale, bundle);
        }

        if bundles.is_empty() {
            return Err(I18nError::NoLocalesFound);
        }

        // Validate that non-default locales have all keys present in en-US.
        for (locale, bundle) in &bundles {
            if locale == "en-US" {
                continue;
            }
            let missing: Vec<String> = en_us_keys
                .iter()
                .filter(|key| !bundle.has_message(key))
                .cloned()
                .collect();
            if !missing.is_empty() {
                warn!(
                    "Locale '{}' is missing {} keys: {:?}",
                    locale,
                    missing.len(),
                    missing
                );
            }
        }

        Ok(Self {
            bundles,
            en_us_keys,
            current_locale: "en-US".to_string(),
            fallback_locale: "en-US".to_string(),
        })
    }

    /// Retrieve a localized string by key from the active locale,
    /// falling back to `en-US` if the key is missing.
    pub fn get(&self, key: &str) -> Option<String> {
        self.lookup(key, None)
    }

    /// Retrieve a localized string with Fluent variable substitution.
    pub fn get_with_args(
        &self,
        key: &str,
        args: &HashMap<&str, fluent::FluentValue>,
    ) -> Option<String> {
        let mut fluent_args = FluentArgs::new();
        for (k, v) in args {
            fluent_args.set(*k, v.clone());
        }
        self.lookup(key, Some(&fluent_args))
    }

    /// Internal lookup: try current locale, then fall back to en-US.
    fn lookup(&self, key: &str, args: Option<&FluentArgs>) -> Option<String> {
        // Try current locale first.
        if let Some(bundle) = self.bundles.get(&self.current_locale) {
            if let Some(msg) = bundle.get_message(key) {
                let mut errors = Vec::new();
                let pattern = msg.value()?;
                let result = bundle.format_pattern(pattern, args, &mut errors);
                if errors.is_empty() {
                    return Some(result.into_owned());
                }
            }
        }

        // Fall back to en-US.
        if let Some(bundle) = self.bundles.get(&self.fallback_locale) {
            if let Some(msg) = bundle.get_message(key) {
                let mut errors = Vec::new();
                let pattern = msg.value()?;
                let result = bundle.format_pattern(pattern, args, &mut errors);
                if errors.is_empty() {
                    return Some(result.into_owned());
                }
            }
        }

        None
    }

    /// Switch the active locale at runtime.
    pub fn set_locale(&mut self, locale: &str) {
        if self.bundles.contains_key(locale) {
            self.current_locale = locale.to_string();
            info!("Switched UI locale to: {}", locale);
        } else {
            warn!(
                "Requested locale '{}' not found; staying on '{}'",
                locale, self.current_locale
            );
        }
    }

    /// Return the list of loaded locale identifiers.
    pub fn available_locales(&self) -> Vec<&str> {
        self.bundles.keys().map(|s| s.as_str()).collect()
    }
}
