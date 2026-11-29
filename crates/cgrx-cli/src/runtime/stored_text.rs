use std::{
    cell::RefCell,
    collections::HashSet,
    fmt,
    ops::Deref,
    sync::{Arc, OnceLock},
};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, Visitor},
};

thread_local! {
    static TAGS: RefCell<Option<HashSet<Arc<Vec<String>>>>> = const { RefCell::new(None) };
    static POOL: RefCell<Option<HashSet<StoredText>>> = const { RefCell::new(None) };
}

/// Pool only during one generation decode; unused entries are not retained by the runtime.
pub(super) fn with_pool<T>(decode: impl FnOnce() -> T) -> T {
    struct Restore(
        Option<HashSet<StoredText>>,
        Option<HashSet<Arc<Vec<String>>>>,
    );
    impl Drop for Restore {
        fn drop(&mut self) {
            POOL.with(|pool| pool.replace(self.0.take()));
            TAGS.with(|pool| pool.replace(self.1.take()));
        }
    }
    let _restore = Restore(
        POOL.with(|pool| pool.replace(Some(HashSet::new()))),
        TAGS.with(|pool| pool.replace(Some(HashSet::new()))),
    );
    decode()
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) struct StoredText(Arc<Box<str>>);

impl StoredText {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for StoredText {
    fn default() -> Self {
        static EMPTY: OnceLock<StoredText> = OnceLock::new();
        EMPTY.get_or_init(|| Self(Arc::new("".into()))).clone()
    }
}

impl From<&str> for StoredText {
    fn from(text: &str) -> Self {
        if text.is_empty() {
            return Self::default();
        }
        POOL.with(|pool| {
            let mut pool = pool.borrow_mut();
            let Some(pool) = pool.as_mut() else {
                return Self(Arc::new(text.into()));
            };
            if let Some(existing) = pool.get(text) {
                return existing.clone();
            }
            let text = Self(Arc::new(text.into()));
            pool.insert(text.clone());
            text
        })
    }
}

impl From<String> for StoredText {
    fn from(text: String) -> Self {
        Self::from(text.as_str())
    }
}

impl Deref for StoredText {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl std::borrow::Borrow<str> for StoredText {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for StoredText {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<std::path::Path> for StoredText {
    fn as_ref(&self) -> &std::path::Path {
        std::path::Path::new(self.as_str())
    }
}

impl fmt::Display for StoredText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(f)
    }
}

impl PartialEq<&str> for StoredText {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for StoredText {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other
    }
}

impl Serialize for StoredText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self)
    }
}

impl<'de> Deserialize<'de> for StoredText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextVisitor;
        impl Visitor<'_> for TextVisitor {
            type Value = StoredText;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a document string")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(value.into())
            }
        }
        deserializer.deserialize_str(TextVisitor)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct StoredTags(Arc<Vec<String>>);

impl From<Vec<String>> for StoredTags {
    fn from(tags: Vec<String>) -> Self {
        if tags.is_empty() {
            static EMPTY: OnceLock<Arc<Vec<String>>> = OnceLock::new();
            return Self(EMPTY.get_or_init(|| Arc::new(Vec::new())).clone());
        }
        TAGS.with(|pool| {
            let mut pool = pool.borrow_mut();
            let Some(pool) = pool.as_mut() else {
                return Self(Arc::new(tags));
            };
            if let Some(existing) = pool.get(&tags) {
                return Self(existing.clone());
            }
            let tags = Arc::new(tags);
            pool.insert(tags.clone());
            Self(tags)
        })
    }
}

impl Default for StoredTags {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl StoredTags {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Deref for StoredTags {
    type Target = Vec<String>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for StoredTags {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.0)
    }
}

impl Serialize for StoredTags {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.as_slice().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for StoredTags {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<String>::deserialize(deserializer).map(Self::from)
    }
}

impl AsRef<std::ffi::OsStr> for StoredText {
    fn as_ref(&self) -> &std::ffi::OsStr {
        std::ffi::OsStr::new(self.as_str())
    }
}

impl PartialEq<StoredText> for String {
    fn eq(&self, other: &StoredText) -> bool {
        other.eq(self)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_equal_decoded_bytes_only_within_a_pool() {
        let input = r#"["alpha\nbeta","alpha\u000abeta","other"]"#;
        let a: Vec<StoredText> = with_pool(|| serde_json::from_str(input)).unwrap();
        assert!(Arc::ptr_eq(&a[0].0, &a[1].0));
        assert!(!Arc::ptr_eq(&a[0].0, &a[2].0));
        let b: Vec<StoredText> = with_pool(|| serde_json::from_str(input)).unwrap();
        assert!(!Arc::ptr_eq(&a[0].0, &b[0].0));
        assert_eq!(
            serde_json::to_value(&a).unwrap(),
            serde_json::from_str::<serde_json::Value>(input).unwrap()
        );
    }
    #[test]
    fn shared_tags_detach_before_mutation() {
        let mut values: Vec<StoredTags> =
            with_pool(|| serde_json::from_str(r#"[["EXACT_CALL"],["EXACT_CALL"]]"#)).unwrap();
        assert!(Arc::ptr_eq(&values[0].0, &values[1].0));
        values[0].push("extra".to_owned());
        assert_eq!(values[1].as_slice(), ["EXACT_CALL"]);
        assert_eq!(
            serde_json::to_string(&values).unwrap(),
            r#"[["EXACT_CALL","extra"],["EXACT_CALL"]]"#
        );
    }
}
