use super::{unavailable, ResourceError, Result};
use sha2::{Digest, Sha256};
use std::str::FromStr;

const DEFAULT_LIMIT: u32 = 50;
const PAGE_BYTES: usize = 3 * 1024 * 1024;
const STALE: ResourceError = ResourceError::Conflict("task_center_cursor_stale");

pub(super) struct Page<K> {
    pub after: Option<K>,
    limit: usize,
    bytes: usize,
    marker: Option<String>,
    filter: String,
}

impl<K: FromStr + ToString> Page<K> {
    pub fn new(limit: Option<u32>, cursor: Option<&str>, filter: String) -> Result<Self> {
        let limit = limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=orkestr_v2_contracts::ledger::LEDGER_PAGE_MAX).contains(&limit) {
            return Err(ResourceError::Invalid);
        }
        let (marker, after) = match cursor {
            None => (None, None),
            Some(cursor) if cursor.len() <= 160 => {
                let (marker, key) = cursor.split_once('.').ok_or(ResourceError::Invalid)?;
                if !orkestr_v2_contracts::ledger::valid_ledger_digest(marker) {
                    return Err(ResourceError::Invalid);
                }
                let key = key.parse().map_err(|_| ResourceError::Invalid)?;
                (Some(marker.to_owned()), Some(key))
            }
            Some(_) => return Err(ResourceError::Invalid),
        };
        Ok(Self {
            after,
            limit: limit as usize,
            bytes: PAGE_BYTES,
            marker,
            filter,
        })
    }

    pub fn marker(&self, revision: &str) -> Result<String> {
        let mut hash = Sha256::new();
        hash.update(revision.as_bytes());
        hash.update(self.filter.as_bytes());
        let current = format!("{:x}", hash.finalize());
        if self
            .marker
            .as_ref()
            .is_some_and(|marker| *marker != current)
        {
            return Err(STALE);
        }
        Ok(current)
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

    pub fn next(&self, marker: &str, last: K) -> String {
        format!("{marker}.{}", last.to_string())
    }
}
