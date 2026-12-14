//! Edit the IDE's JSONC in place without serializing unrelated editor preferences.
use std::{fs, io::Write, path::Path};

use jsonc_parser::{
    cst::{CstInputValue, CstObject, CstRootNode},
    ParseOptions,
};
use serde_json::Value;
use tempfile::NamedTempFile;

use crate::{Error, Result};

pub(super) struct Desktop<'a> {
    path: &'a Path,
    original: Option<String>,
    root: CstRootNode,
    object: CstObject,
}

impl<'a> Desktop<'a> {
    pub fn read(path: &'a Path) -> Result<Self> {
        let original = match fs::read_to_string(path) {
            Ok(data) => Some(data),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let root = CstRootNode::parse(
            original.as_deref().unwrap_or_default(),
            &ParseOptions {
                allow_missing_commas: false,
                ..Default::default()
            },
        )
        .map_err(|error| {
            Error::Config(format!(
                "invalid Cursor settings JSONC at line {}, column {}",
                error.line_display(),
                error.column_display()
            ))
        })?;
        let object = root
            .object_value_or_create()
            .ok_or_else(|| Error::Config("Cursor settings must be a JSON object".into()))?;
        // The CST edits the first occurrence, while the IDE uses the last one.
        // An ambiguous proxy address must not trigger automatic repair.
        let mut seen = std::collections::HashSet::new();
        for name in object
            .properties()
            .iter()
            .filter_map(|prop| prop.decoded_name())
        {
            if matches!(
                name.as_str(),
                super::PROXY_KEY
                    | super::PRINCIPAL
                    | super::SUPPORT
                    | super::DISABLE_HTTP2
                    | super::DISABLE_SSE
                    | super::SYSTEM_CERTIFICATES
            ) && !seen.insert(name)
            {
                return Err(Error::Config(
                    "duplicate Cursor proxy or HTTP setting".into(),
                ));
            }
        }
        Ok(Self {
            path,
            original,
            root,
            object,
        })
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        self.object.get(key)?.to_serde_value()
    }

    pub fn set(&self, key: &str, value: impl Copy + Into<CstInputValue> + Into<Value>) {
        match self.object.get(key) {
            Some(prop) if prop.to_serde_value() == Some(value.into()) => {}
            Some(prop) => prop.set_value(value.into()),
            None => {
                self.object.append(key, value.into());
            }
        }
    }

    pub fn remove(&self, key: &str) {
        if let Some(prop) = self.object.get(key) {
            prop.remove();
        }
    }

    pub fn save(self) -> Result<()> {
        let updated = self.root.to_string();
        if self.original.as_deref() == Some(updated.as_str()) {
            return Ok(());
        }
        let parent = self
            .path
            .parent()
            .expect("desktop settings always have a parent");
        fs::create_dir_all(parent)?;
        let mut temp = NamedTempFile::new_in(parent)?;
        temp.write_all(updated.as_bytes())?;
        if let Some(original) = self.original {
            let metadata = fs::symlink_metadata(self.path)?;
            if !metadata.is_file() || metadata.permissions().readonly() {
                return Err(Error::Config(
                    "Cursor settings are not a writable regular file".into(),
                ));
            }
            temp.as_file().set_permissions(metadata.permissions())?;
            // Never replace an editor save made while the repair was being prepared.
            if fs::read_to_string(self.path)? != original {
                return Err(Error::Config(
                    "Cursor settings changed during update".into(),
                ));
            }
            temp.persist(self.path).map_err(|error| error.error)?;
        } else {
            temp.persist_noclobber(self.path)
                .map_err(|error| error.error)?;
        }
        Ok(())
    }
}
