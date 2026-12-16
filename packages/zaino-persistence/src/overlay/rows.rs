//! One block's writes in one allocation.

use std::sync::Arc;

use bytes::{Bytes, BytesMut};

use crate::backend::{Namespace, WriteOp};
use crate::error::{CommitError, ReadError};

/// Where one op's bytes end in the block's, each starting where the last
/// ended.
#[derive(Debug, Clone, Copy)]
struct Mark {
    namespace: Namespace,
    key_end: usize,
    /// `None`: a delete.
    value_end: Option<usize>,
}

/// A row: its bytes are slices of the block's.
pub(super) struct Row {
    pub(super) namespace: Namespace,
    pub(super) key: Bytes,
    /// `None`: a delete.
    pub(super) value: Option<Bytes>,
}

/// What one block wrote, in order: every key and value in one allocation, so
/// a block's rows are freed in one piece. Cloning shares it.
#[derive(Debug, Clone, Default)]
pub struct Rows {
    bytes: Bytes,
    marks: Arc<[Mark]>,
}

impl Rows {
    pub(super) fn pack(ops: &[WriteOp]) -> Self {
        let len = ops.iter().fold(0usize, |len, op| {
            let (_, key, value) = parts(op);
            len.saturating_add(key.len())
                .saturating_add(value.map_or(0, <[u8]>::len))
        });
        let mut bytes = BytesMut::with_capacity(len);
        let marks = ops
            .iter()
            .map(|op| {
                let (namespace, key, value) = parts(op);
                bytes.extend_from_slice(key);
                let key_end = bytes.len();
                let value_end = value.map(|value| {
                    bytes.extend_from_slice(value);
                    bytes.len()
                });
                Mark {
                    namespace,
                    key_end,
                    value_end,
                }
            })
            .collect();
        Self {
            bytes: bytes.freeze(),
            marks,
        }
    }

    /// The rows in the order written.
    pub(super) fn iter(&self) -> impl Iterator<Item = Result<Row, CommitError>> + '_ {
        let mut at = 0usize;
        self.marks.iter().map(move |mark| {
            let key = self.slice(mark.namespace, at, mark.key_end)?;
            at = mark.key_end;
            let value = match mark.value_end {
                Some(end) => {
                    let value = self.slice(mark.namespace, at, end)?;
                    at = end;
                    Some(value)
                }
                None => None,
            };
            Ok(Row {
                namespace: mark.namespace,
                key,
                value,
            })
        })
    }

    /// The ops these rows were packed from.
    pub(super) fn ops(&self) -> Result<Vec<WriteOp>, CommitError> {
        let op = |row: Row| match row.value {
            Some(value) => WriteOp::Put {
                namespace: row.namespace,
                key: row.key.to_vec(),
                value: value.to_vec(),
            },
            None => WriteOp::Delete {
                namespace: row.namespace,
                key: row.key.to_vec(),
            },
        };
        self.iter().map(|row| row.map(op)).collect()
    }

    fn slice(&self, namespace: Namespace, start: usize, end: usize) -> Result<Bytes, CommitError> {
        if start > end || end > self.bytes.len() {
            return Err(CommitError::from_check(ReadError::RangeOutOfBounds {
                namespace: namespace.to_string(),
                len: self.bytes.len(),
                start,
                end,
            }));
        }
        Ok(self.bytes.slice(start..end))
    }
}

fn parts(op: &WriteOp) -> (Namespace, &[u8], Option<&[u8]>) {
    match op {
        WriteOp::Put {
            namespace,
            key,
            value,
        } => (*namespace, key, Some(value)),
        WriteOp::Delete { namespace, key } => (*namespace, key, None),
    }
}
