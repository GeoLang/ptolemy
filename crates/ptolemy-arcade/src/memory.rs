// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::mem::size_of;
use std::sync::{Arc, Mutex};

use crate::ArcadeError;
use crate::value::{
    ArrayRef, Feature, FeatureSet, Geometry, SpatialReference, Value, WhereTerm, lock,
};

pub const MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;

pub fn over_memory_limit() -> ArcadeError {
    ArcadeError::new(format!(
        "the expression needs more than {} MiB of memory",
        MEMORY_LIMIT_BYTES / (1024 * 1024)
    ))
}

// an Arc's two counts, a Mutex and a Vec's pointer, length and capacity
const CONTAINER_BYTES: usize = 64;
pub const TEXT_BYTES: usize = 2 * size_of::<Value>() + 16;

// every value an expression makes stays in `made` until nothing else owns it
#[derive(Default)]
pub struct Memory {
    made: Vec<Value>,
    kept_bytes: usize,
    added_bytes: usize,
}

impl Memory {
    pub fn charge(&mut self, bytes: usize) -> Result<(), ArcadeError> {
        self.added_bytes = self.added_bytes.saturating_add(bytes);
        if self.added_bytes > MEMORY_LIMIT_BYTES {
            self.free_unowned();
            self.kept_bytes = self.made.iter().map(own_bytes).sum();
            self.added_bytes = bytes;
        }
        if self.kept_bytes.saturating_add(bytes) > MEMORY_LIMIT_BYTES {
            return Err(over_memory_limit());
        }
        Ok(())
    }

    pub fn charge_items(&mut self, count: usize) -> Result<(), ArcadeError> {
        self.charge(count.saturating_mul(size_of::<Value>()))
    }

    pub fn charge_entry(&mut self, key: &str) -> Result<(), ArcadeError> {
        self.charge(size_of::<(String, Value)>() + key.len())
    }

    pub fn keep(&mut self, value: Value) -> Result<Value, ArcadeError> {
        let mut new = Vec::new();
        collect_new(&value, &mut new);
        self.keep_new(new)?;
        Ok(value)
    }

    pub fn keep_array(&mut self, items: Vec<Value>) -> Result<ArrayRef, ArcadeError> {
        let items = Arc::new(Mutex::new(items));
        let mut new = vec![Value::Array(items.clone())];
        lock(&items)
            .iter()
            .for_each(|item| collect_new(item, &mut new));
        self.keep_new(new)?;
        Ok(items)
    }

    fn keep_new(&mut self, mut new: Vec<Value>) -> Result<(), ArcadeError> {
        self.charge(new.iter().map(own_bytes).sum())?;
        self.made.append(&mut new);
        Ok(())
    }

    fn free_unowned(&mut self) {
        // one pass in each direction, since a value can own an older or a newer one
        for _ in 0..2 {
            self.made.reverse();
            self.made.retain(|value| owners(value) != Some(1));
        }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // emptied while `made` still owns every value, so no drop nests and cycles are freed
        for value in &self.made {
            match value {
                Value::Array(items) => {
                    let emptied = std::mem::take(&mut *lock(items));
                    drop(emptied);
                }
                Value::Dictionary(dictionary) => {
                    let emptied = std::mem::take(&mut *lock(dictionary));
                    drop(emptied);
                }
                _ => {}
            }
        }
        while self.made.pop().is_some() {}
    }
}

fn owners(value: &Value) -> Option<usize> {
    match value {
        Value::Text(text) => Some(Arc::strong_count(text)),
        Value::Array(items) => Some(Arc::strong_count(items)),
        Value::Dictionary(dictionary) => Some(Arc::strong_count(dictionary)),
        Value::Feature(feature) => Some(Arc::strong_count(feature)),
        Value::Geometry(geometry) => Some(Arc::strong_count(geometry)),
        Value::FeatureSet(set) => Some(Arc::strong_count(set)),
        Value::Null
        | Value::Boolean(_)
        | Value::Number(_)
        | Value::Date(_)
        | Value::DateOnly(_)
        | Value::Time(_)
        | Value::Datastore
        | Value::Function(_)
        | Value::Builtin(_) => None,
    }
}

// a value already in `Memory::made` has at least two owners
fn collect_new(value: &Value, new: &mut Vec<Value>) {
    if owners(value) != Some(1) {
        return;
    }
    new.push(value.clone());
    match value {
        Value::Array(items) => lock(items).iter().for_each(|item| collect_new(item, new)),
        Value::Dictionary(dictionary) => lock(dictionary)
            .entries()
            .iter()
            .for_each(|(_, item)| collect_new(item, new)),
        Value::Feature(feature) => collect_new_attributes(feature, new),
        Value::FeatureSet(set) => {
            if let FeatureSet::DistinctRows(rows) = &**set {
                for row in rows.iter().filter(|row| Arc::strong_count(row) == 1) {
                    new.push(Value::Feature(row.clone()));
                    collect_new_attributes(row, new);
                }
            }
        }
        _ => {}
    }
}

fn collect_new_attributes(feature: &Feature, new: &mut Vec<Value>) {
    for (_, item) in &feature.attributes {
        collect_new(item, new);
    }
}

fn entries_bytes(entries: &[(String, Value)]) -> usize {
    entries
        .iter()
        .map(|(key, _)| size_of::<(String, Value)>() + key.len())
        .sum()
}

pub fn geometry_bytes(geometry: &Geometry) -> usize {
    let wkt_bytes = match &geometry.spatial_reference {
        Some(SpatialReference::Wkt(wkt)) => wkt.len(),
        _ => 0,
    };
    size_of::<Geometry>() + CONTAINER_BYTES + geometry.wkb.len() + wkt_bytes
}

fn feature_bytes(feature: &Feature) -> usize {
    size_of::<Feature>()
        + CONTAINER_BYTES
        + entries_bytes(&feature.attributes)
        + feature.geometry.as_ref().map_or(0, geometry_bytes)
}

pub fn read_feature_bytes(feature: &Feature) -> usize {
    let mut attributes = Vec::new();
    collect_new_attributes(feature, &mut attributes);
    feature_bytes(feature) + attributes.iter().map(own_bytes).sum::<usize>()
}

fn feature_set_bytes(set: &FeatureSet) -> usize {
    let query = match set {
        FeatureSet::DistinctRows(rows) => return size_of_val(rows.as_slice()) + CONTAINER_BYTES,
        FeatureSet::Query(query) => query,
    };
    let limited = query
        .limited
        .iter()
        .map(|rows| (&rows.filters, &rows.spatial_filters, &rows.order));
    let steps = limited.chain([(&query.filters, &query.spatial_filters, &query.order)]);
    let steps_bytes: usize = steps
        .map(|(filters, spatial_filters, order)| {
            let filters_bytes: usize = filters
                .iter()
                .map(|term| match term {
                    WhereTerm::Sql { clause, variables } => clause.len() + entries_bytes(variables),
                    WhereTerm::Equals { field, .. } => field.len(),
                })
                .sum();
            let shapes_bytes: usize = spatial_filters
                .iter()
                .map(|filter| geometry_bytes(&filter.geometry))
                .sum();
            size_of_val(filters.as_slice())
                + filters_bytes
                + shapes_bytes
                + order.as_ref().map_or(0, String::len)
        })
        .sum();
    let fields_bytes: usize = query
        .fields
        .iter()
        .flatten()
        .map(|field| size_of::<String>() + field.len())
        .sum();
    size_of::<FeatureSet>() + CONTAINER_BYTES + steps_bytes + fields_bytes
}

fn own_bytes(value: &Value) -> usize {
    let content = match value {
        Value::Text(text) => text.len() + TEXT_BYTES - size_of::<Value>(),
        Value::Array(items) => CONTAINER_BYTES + lock(items).capacity() * size_of::<Value>(),
        Value::Dictionary(dictionary) => {
            CONTAINER_BYTES + entries_bytes(lock(dictionary).entries())
        }
        Value::Feature(feature) => feature_bytes(feature),
        Value::Geometry(geometry) => geometry_bytes(geometry),
        Value::FeatureSet(set) => feature_set_bytes(set),
        _ => 0,
    };
    size_of::<Value>() + content
}

// text and copies are made in one call, so their size is limited before the value exists
pub struct Allowance {
    left_bytes: usize,
}

impl Default for Allowance {
    fn default() -> Allowance {
        Allowance {
            left_bytes: MEMORY_LIMIT_BYTES,
        }
    }
}

impl Allowance {
    pub fn spend(&mut self, bytes: usize) -> Result<(), ArcadeError> {
        self.left_bytes = self
            .left_bytes
            .checked_sub(bytes)
            .ok_or_else(over_memory_limit)?;
        Ok(())
    }
}

#[derive(Default)]
pub struct LimitedText {
    text: String,
    allowance: Allowance,
}

impl LimitedText {
    pub fn push(&mut self, piece: &str) -> Result<(), ArcadeError> {
        self.allowance.spend(piece.len())?;
        self.text.push_str(piece);
        Ok(())
    }

    pub fn into_text(self) -> String {
        self.text
    }
}
