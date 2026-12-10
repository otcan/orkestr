use super::{unavailable, ResourceError, Result};
use sha2::{Digest, Sha256};
use std::str::FromStr;

const DEFAULT_LIMIT: u32 = 50;
const PAGE_BYTES: usize = 3 * 1024 * 1024;
pub(in crate::ledger) const STALE: ResourceError =
    ResourceError::Conflict("task_center_cursor_stale");

pub(in crate::ledger) struct Page<K> {
    pub after: Option<K>,
    limit: usize,
    bytes: usize,
    marker: String,
}

impl<K: FromStr + ToString> Page<K> {
    pub fn new(limit: Option<u32>, cursor: Option<&str>, owner: &str, scope: &str) -> Result<Self> {
        let limit = limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=orkestr_v2_contracts::ledger::LEDGER_PAGE_MAX).contains(&limit) {
            return Err(ResourceError::Invalid);
        }
        let mut hash = Sha256::new();
        hash.update(owner.as_bytes());
        hash.update([0]);
        hash.update(scope.as_bytes());
        let marker = format!("{:x}", hash.finalize());
        let after = cursor
            .map(|cursor| {
                if cursor.len() > 160 {
                    return Err(STALE);
                }
                let (scope_marker, key) = cursor.split_once('.').ok_or(STALE)?;
                if scope_marker != marker {
                    return Err(STALE);
                }
                key.parse().map_err(|_| STALE)
            })
            .transpose()?;
        Ok(Self {
            after,
            limit: limit as usize,
            bytes: PAGE_BYTES,
            marker,
        })
    }

    /// Keep one extra candidate to detect whether the next page exists.
    pub fn candidates(&self) -> usize {
        self.limit + 1
    }

    pub fn fits(&mut self, shown: usize, row: &impl serde::Serialize) -> Result<bool> {
        if shown == self.limit {
            return Ok(false);
        }
        let bytes = serde_json::to_vec(row).map_err(unavailable)?.len() + 1;
        if bytes > self.bytes {
            if shown == 0 {
                // Stored field bounds make this unreachable for a valid row.
                return Err(ResourceError::Unavailable);
            }
            return Ok(false);
        }
        self.bytes -= bytes;
        Ok(true)
    }

    pub fn next(&self, last: K) -> String {
        format!("{}.{}", self.marker, last.to_string())
    }
}
