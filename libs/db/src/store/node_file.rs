//! A sealed node as one file: its seal, index and data back to back, for
//! stores that would rather keep one object per node than three.
//!
//! ```text
//! "MNODE1" | seal len: u32 LE | seal (postcard) | index len: u64 LE | index | data
//! ```

use crate::seal::SealRecord;

use super::{SealedNode, StoreError};

const MAGIC: &[u8; 6] = b"MNODE1";

/// `node` as one file.
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) fn encode(node: &SealedNode<'_>) -> Result<Vec<u8>, StoreError> {
    let seal = postcard::to_allocvec(&node.seal).map_err(|e| StoreError::Other(e.to_string()))?;
    let mut file =
        Vec::with_capacity(MAGIC.len() + 4 + seal.len() + 8 + node.index.len() + node.data.len());
    file.extend_from_slice(MAGIC);
    file.extend_from_slice(&(seal.len() as u32).to_le_bytes());
    file.extend_from_slice(&seal);
    file.extend_from_slice(&(node.index.len() as u64).to_le_bytes());
    file.extend_from_slice(node.index);
    file.extend_from_slice(node.data);
    Ok(file)
}

/// Split a node file into its seal, index and data.
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) fn decode(bytes: &[u8]) -> Result<(SealRecord, &[u8], &[u8]), StoreError> {
    let corrupt = || StoreError::Other("corrupt node file".into());
    let rest = bytes.strip_prefix(MAGIC.as_slice()).ok_or_else(corrupt)?;
    let (len, rest) = rest.split_first_chunk::<4>().ok_or_else(corrupt)?;
    let seal_len = u32::from_le_bytes(*len) as usize;
    let (seal, rest) = rest.split_at_checked(seal_len).ok_or_else(corrupt)?;
    let seal: SealRecord = postcard::from_bytes(seal).map_err(|_| corrupt())?;
    let (len, rest) = rest.split_first_chunk::<8>().ok_or_else(corrupt)?;
    let index_len = usize::try_from(u64::from_le_bytes(*len)).map_err(|_| corrupt())?;
    let (index, data) = rest.split_at_checked(index_len).ok_or_else(corrupt)?;
    Ok((seal, index, data))
}

#[cfg(test)]
mod tests {
    use metor_proto::types::Timestamp;

    use super::*;

    #[test]
    fn a_node_file_round_trips() {
        let seal = SealRecord {
            start_ts: Timestamp(7),
            end_ts: Timestamp(9),
            count: 1,
            index_len: 3,
            data_len: 5,
            checksum: 42,
            element_size: 5,
        };
        let file = encode(&SealedNode {
            seal,
            index: b"idx",
            data: b"data!",
        })
        .unwrap();
        let (decoded, index, data) = decode(&file).unwrap();
        assert_eq!(decoded, seal);
        assert_eq!(index, b"idx");
        assert_eq!(data, b"data!");
        assert!(decode(&file[..file.len() - 6]).is_err());
        assert!(decode(b"MNODE2").is_err());
    }
}
