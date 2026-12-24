use serde::{Deserialize, Deserializer, Serialize, Serializer, ser::SerializeMap};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use {
    base64::{Engine, engine::general_purpose::STANDARD},
    std::{
        ffi::OsString,
        os::unix::ffi::{OsStrExt, OsStringExt},
    },
};

// A NUL cannot occur in a filesystem name, so old UTF-8 paths remain unambiguous,
// including when used as JSON object keys.
const RAW: &str = "\0unix:";

struct PathRef<'a>(&'a Path);

impl Serialize for PathRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(text) = self.0.to_str() {
            return serializer.serialize_str(text);
        }
        #[cfg(unix)]
        return serializer.serialize_str(&format!(
            "{RAW}{}",
            STANDARD.encode(self.0.as_os_str().as_bytes())
        ));
        #[cfg(not(unix))]
        Err(serde::ser::Error::custom("Path is not UTF-8"))
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct PathKey(PathBuf);

impl<'de> Deserialize<'de> for PathKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if let Some(raw) = text.strip_prefix(RAW) {
            #[cfg(unix)]
            {
                let bytes = STANDARD.decode(raw).map_err(serde::de::Error::custom)?;
                if bytes.contains(&0) {
                    return Err(serde::de::Error::custom("Path contains a NUL"));
                }
                return Ok(Self(OsString::from_vec(bytes).into()));
            }
            #[cfg(not(unix))]
            return Err(serde::de::Error::custom(format!(
                "Cannot restore Unix path {raw}"
            )));
        }
        Ok(Self(text.into()))
    }
}

pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    PathRef(path).serialize(serializer)
}

pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
    Ok(PathKey::deserialize(deserializer)?.0)
}

pub mod optional {
    use super::*;

    pub fn serialize<S: Serializer>(
        path: &Option<PathBuf>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        path.as_deref().map(PathRef).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PathBuf>, D::Error> {
        Ok(Option::<PathKey>::deserialize(deserializer)?.map(|path| path.0))
    }
}

pub mod list {
    use super::*;

    pub fn serialize<S: Serializer>(paths: &[PathBuf], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(paths.iter().map(|path| PathRef(path)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<PathBuf>, D::Error> {
        Ok(Vec::<PathKey>::deserialize(deserializer)?
            .into_iter()
            .map(|path| path.0)
            .collect())
    }
}

pub mod map {
    use super::*;

    pub fn serialize<S: Serializer, V: Serialize>(
        entries: &BTreeMap<PathBuf, V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(entries.len()))?;
        for (path, value) in entries {
            map.serialize_entry(&PathRef(path), value)?;
        }
        map.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>, V: Deserialize<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<PathBuf, V>, D::Error> {
        Ok(BTreeMap::<PathKey, V>::deserialize(deserializer)?
            .into_iter()
            .map(|(path, value)| (path.0, value))
            .collect())
    }
}
