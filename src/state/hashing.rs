//! Adds tagged values to a hash so that different lists of values never look alike.

use sha2::{Digest, Sha256};

pub(super) fn hash_len(hasher: &mut Sha256, tag: &[u8], len: usize) {
    hasher.update(tag);
    hasher.update(b":");
    hasher.update((len as u64).to_le_bytes());
}

pub(super) fn hash_field(hasher: &mut Sha256, tag: &[u8], value: Option<&str>) {
    match value {
        Some(v) => hash_bytes(hasher, tag, v.as_bytes()),
        None => {
            hasher.update(tag);
            hasher.update(b":0");
        }
    }
}

pub(super) fn hash_bytes(hasher: &mut Sha256, tag: &[u8], value: &[u8]) {
    hasher.update(tag);
    hasher.update(b":1:");
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

pub(super) fn hash_list(hasher: &mut Sha256, tag: &[u8], items: &[String]) {
    hash_len(hasher, tag, items.len());
    for item in items {
        hash_field(hasher, b"i", Some(item.as_str()));
    }
}
