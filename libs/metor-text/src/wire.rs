//! How an [`Op`] is written: by name where people read it, and compactly elsewhere, since a
//! format that doesn't name fields can't leave any out.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{Anchor, Lamport, Op, Span, Version};

#[derive(Serialize, Deserialize)]
#[serde(remote = "Op", tag = "kind", rename_all = "snake_case")]
enum Named {
    Edit {
        id: Lamport,
        version: Version,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        deletes: Vec<Span>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<Anchor>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
    },
    Undo {
        id: Lamport,
        version: Version,
        counts: Vec<(Lamport, u32)>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Op")]
enum Compact {
    Edit {
        id: Lamport,
        version: Version,
        deletes: Vec<Span>,
        after: Option<Anchor>,
        text: String,
    },
    Undo {
        id: Lamport,
        version: Version,
        counts: Vec<(Lamport, u32)>,
    },
}

impl Serialize for Op {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match serializer.is_human_readable() {
            true => Named::serialize(self, serializer),
            false => Compact::serialize(self, serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Op {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match deserializer.is_human_readable() {
            true => Named::deserialize(deserializer),
            false => Compact::deserialize(deserializer),
        }
    }
}
