// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! Schema definitions and validation for datasets.
//!
//! Allows defining typed schemas per dataset — required fields, allowed values,
//! geometry type constraints — and validates features against them on commit.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::dataset::GeometryType;
use crate::diff::NativeGeometry;
use crate::geoconvert::{WkbKind, wkb_shape};

/// Schema definition for a dataset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetSchema {
    pub dataset_id: Uuid,
    pub fields: Vec<FieldDef>,
    pub geometry_rules: GeometryRules,
}

/// Definition of a property field.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldDef {
    pub name: String,
    pub field_type: FieldType,
    pub required: bool,
    /// Human label for the column, where the source had one. Carried so a
    /// migration does not drop the name its users have always read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Optional: allowed values for enum-like fields
    #[serde(default)]
    pub allowed_values: Vec<serde_json::Value>,
    #[serde(default)]
    pub min: Option<FieldBound>,
    #[serde(default)]
    pub max: Option<FieldBound>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum FieldBound {
    Number(f64),
    Date(#[serde(with = "time::serde::rfc3339")] OffsetDateTime),
}

impl FieldBound {
    fn compare(self, value: &Value) -> Option<Ordering> {
        match self {
            FieldBound::Number(bound) => value.as_f64()?.partial_cmp(&bound),
            FieldBound::Date(bound) => Some(parse_date(value.as_str()?)?.cmp(&bound)),
        }
    }

    pub fn fits(self, field_type: &FieldType) -> bool {
        match self {
            FieldBound::Number(_) => matches!(field_type, FieldType::Integer | FieldType::Float),
            FieldBound::Date(_) => *field_type == FieldType::Date,
        }
    }
}

impl fmt::Display for FieldBound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FieldBound::Number(n) => write!(f, "{n}"),
            FieldBound::Date(d) => write!(f, "{}", d.format(&Rfc3339).map_err(|_| fmt::Error)?),
        }
    }
}

pub fn parse_date(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    String,
    Integer,
    Float,
    Boolean,
    Array,
    Object,
    Date,
}

/// Rules constraining geometry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeometryRules {
    /// If set, features must match this geometry type
    #[serde(default)]
    pub allowed_types: Vec<String>,
    /// If set, geometry must fit within this bounding box
    #[serde(default)]
    pub bounds: Option<BoundingBox>,
    /// Max number of vertices (prevent overly complex geometries)
    #[serde(default)]
    pub max_vertices: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoundingBox {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

/// Validation error returned when a feature fails a schema check.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationError {
    pub feature_id: Uuid,
    pub field: Option<String>,
    pub rule: String,
    pub message: String,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "feature {}: {}: {}",
            self.feature_id, self.rule, self.message
        )
    }
}

pub fn violation_lines(violations: &[impl ToString]) -> String {
    violations
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Data quality report for a branch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityReport {
    pub branch_id: Uuid,
    pub total_features: i64,
    pub valid_features: i64,
    pub errors: Vec<ValidationError>,
    pub statistics: QualityStatistics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityStatistics {
    pub null_geometry_count: i64,
    pub invalid_geometry_count: i64,
    pub null_fields: Vec<FieldNullCount>,
    pub out_of_bounds_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldNullCount {
    pub field_name: String,
    pub null_count: i64,
}

// ─── Schema Validation ──────────────────────────────────────────────

impl DatasetSchema {
    /// Validate a feature's properties against this schema.
    /// Returns a list of validation errors (empty = valid).
    pub fn validate_properties(
        &self,
        feature_id: Uuid,
        properties: &serde_json::Value,
    ) -> Vec<ValidationError> {
        let mut errors = Vec::new();
        let obj = match properties.as_object() {
            Some(o) => o,
            None => {
                errors.push(ValidationError {
                    feature_id,
                    field: None,
                    rule: "properties_type".into(),
                    message: "properties must be a JSON object".into(),
                });
                return errors;
            }
        };

        for field in &self.fields {
            let value = obj.get(&field.name);

            // Required check
            if field.required && (value.is_none() || value == Some(&serde_json::Value::Null)) {
                errors.push(ValidationError {
                    feature_id,
                    field: Some(field.name.clone()),
                    rule: "required".into(),
                    message: format!("field '{}' is required", field.name),
                });
                continue;
            }

            let Some(val) = value else { continue };
            if val.is_null() {
                continue;
            }

            if !value_fits(val, &field.field_type) {
                errors.push(ValidationError {
                    feature_id,
                    field: Some(field.name.clone()),
                    rule: "type".into(),
                    message: format!(
                        "field '{}' expected type {:?}, got {}",
                        field.name,
                        field.field_type,
                        json_type_name(val)
                    ),
                });
                continue;
            }

            // Allowed values check
            if !field.allowed_values.is_empty() && !field.allowed_values.contains(val) {
                errors.push(ValidationError {
                    feature_id,
                    field: Some(field.name.clone()),
                    rule: "allowed_values".into(),
                    message: format!("field '{}' value not in allowed set", field.name),
                });
            }

            for (bound, rule, outside) in [
                (field.min, "min", Ordering::Less),
                (field.max, "max", Ordering::Greater),
            ] {
                let Some(bound) = bound else { continue };
                if bound.compare(val) == Some(outside) {
                    errors.push(ValidationError {
                        feature_id,
                        field: Some(field.name.clone()),
                        rule: rule.into(),
                        message: format!(
                            "field '{}' value {} is outside {rule} {bound}",
                            field.name,
                            text_of(val)
                        ),
                    });
                }
            }
        }

        errors
    }
}

impl DatasetSchema {
    pub fn check_definition(&self, domains: &[Domain]) -> Result<(), String> {
        for field in &self.fields {
            let name = &field.name;
            for bound in [field.min, field.max].into_iter().flatten() {
                if !bound.fits(&field.field_type) {
                    return Err(format!(
                        "field '{name}' is {:?} and has bound {bound}",
                        field.field_type
                    ));
                }
            }
            let Some(domain_name) = &field.domain else {
                continue;
            };
            let domain = domains
                .iter()
                .find(|domain| domain.name == *domain_name)
                .ok_or_else(|| {
                    format!("field '{name}' names domain '{domain_name}', which the dataset does not have")
                })?;
            if !domain.fits(&field.field_type) {
                return Err(format!(
                    "field '{name}' is {:?} and domain '{domain_name}' is {:?}",
                    field.field_type, domain.field_type
                ));
            }
        }
        Ok(())
    }
}

fn json_type_name(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

pub fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// ─── Write rules ────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DomainFieldType {
    String,
    Integer,
    Float,
    Date,
}

impl DomainFieldType {
    fn field_type(self) -> FieldType {
        match self {
            DomainFieldType::String => FieldType::String,
            DomainFieldType::Integer => FieldType::Integer,
            DomainFieldType::Float => FieldType::Float,
            DomainFieldType::Date => FieldType::Date,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DomainFieldType::String => "string",
            DomainFieldType::Integer => "integer",
            DomainFieldType::Float => "float",
            DomainFieldType::Date => "date",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodedValue {
    pub code: Value,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DomainConstraint {
    Coded(Vec<CodedValue>),
    Range {
        min: f64,
        max: f64,
    },
    DateRange {
        min: OffsetDateTime,
        max: OffsetDateTime,
    },
}

#[derive(Debug, Clone)]
pub struct Domain {
    pub id: Uuid,
    pub name: String,
    pub field_type: DomainFieldType,
    pub constraint: DomainConstraint,
}

impl Domain {
    pub fn new(
        id: Uuid,
        name: String,
        field_type: DomainFieldType,
        constraint: DomainConstraint,
    ) -> Result<Domain, String> {
        match (&constraint, field_type) {
            (DomainConstraint::Coded(_), DomainFieldType::Date) => {
                return Err("a date domain must be a range".into());
            }
            (DomainConstraint::Coded(values), _) => {
                if let Some(bad) = values
                    .iter()
                    .find(|value| !value_fits(&value.code, &field_type.field_type()))
                {
                    return Err(format!("code {} is not a {field_type:?} value", bad.code));
                }
            }
            (
                DomainConstraint::Range { min, max },
                DomainFieldType::Integer | DomainFieldType::Float,
            ) => {
                if min > max {
                    return Err(format!("range_min {min} is above range_max {max}"));
                }
            }
            (DomainConstraint::Range { .. }, _) => {
                return Err(format!("a {field_type:?} domain cannot be a numeric range"));
            }
            (DomainConstraint::DateRange { min, max }, DomainFieldType::Date) => {
                if min > max {
                    return Err("range_min_date is after range_max_date".into());
                }
            }
            (DomainConstraint::DateRange { .. }, _) => {
                return Err(format!("a {field_type:?} domain cannot be a date range"));
            }
        }
        Ok(Domain {
            id,
            name,
            field_type,
            constraint,
        })
    }

    pub fn admits(&self, value: &Value) -> bool {
        match &self.constraint {
            DomainConstraint::Coded(values) => values.iter().any(|coded| match self.field_type {
                DomainFieldType::String => coded.code == *value,
                _ => coded.code.as_f64().is_some() && coded.code.as_f64() == value.as_f64(),
            }),
            DomainConstraint::Range { min, max } => {
                value.as_f64().is_some_and(|x| *min <= x && x <= *max)
            }
            DomainConstraint::DateRange { min, max } => value
                .as_str()
                .and_then(parse_date)
                .is_some_and(|date| *min <= date && date <= *max),
        }
    }

    pub fn fits(&self, field_type: &FieldType) -> bool {
        self.field_type.field_type() == *field_type
    }
}

pub fn value_fits(value: &Value, field_type: &FieldType) -> bool {
    match field_type {
        FieldType::String => value.is_string(),
        FieldType::Integer => value.is_i64() || value.is_u64(),
        FieldType::Float => value.is_number(),
        FieldType::Boolean => value.is_boolean(),
        FieldType::Array => value.is_array(),
        FieldType::Object => value.is_object(),
        FieldType::Date => value.as_str().and_then(parse_date).is_some(),
    }
}

#[derive(Debug, Clone)]
pub struct Subtype {
    pub code: i32,
    pub name: String,
    pub default_values: Map<String, Value>,
    pub domain_assignments: HashMap<String, Uuid>,
}

#[derive(Debug, Clone)]
pub struct Subtypes {
    pub field: String,
    pub default_code: Option<i32>,
    pub subtypes: Vec<Subtype>,
}

impl Subtypes {
    fn find(&self, code: i64) -> Option<&Subtype> {
        self.subtypes
            .iter()
            .find(|subtype| i64::from(subtype.code) == code)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionOperation {
    Insert,
    Update,
    Delete,
}

impl VersionOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            VersionOperation::Insert => "insert",
            VersionOperation::Update => "update",
            VersionOperation::Delete => "delete",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedVersion {
    pub feature_id: Uuid,
    pub operation: VersionOperation,
    pub geometry_wkb: Option<Vec<u8>>,
    pub properties: Value,
    pub native: Option<NativeGeometry>,
    pub valid_from: Option<OffsetDateTime>,
    pub valid_to: Option<OffsetDateTime>,
}

pub fn unreadable_geometry(version: &ResolvedVersion) -> Option<ValidationError> {
    let native = version.native.as_ref().map(NativeGeometry::wkb);
    let error = [version.geometry_wkb.as_deref(), native]
        .into_iter()
        .flatten()
        .find_map(|wkb| wkb_shape(wkb).err())?;
    Some(ValidationError {
        feature_id: version.feature_id,
        field: None,
        rule: "geometry_type".into(),
        message: error.to_string(),
    })
}

#[derive(Debug, Clone)]
pub struct DatasetWriteRules {
    pub schema: Option<DatasetSchema>,
    pub geometry_type: GeometryType,
    pub domains: Vec<Domain>,
    pub subtypes: Option<Subtypes>,
}

impl DatasetWriteRules {
    pub fn apply_insert_defaults(&self, properties: &mut Value) {
        let Some(subtypes) = &self.subtypes else {
            return;
        };
        let Some(object) = properties.as_object_mut() else {
            return;
        };
        let named = object.get(&subtypes.field).filter(|value| !value.is_null());
        let code = match (named, subtypes.default_code) {
            (Some(value), _) => value.as_i64(),
            (None, Some(default)) => {
                object.insert(subtypes.field.clone(), Value::from(default));
                Some(i64::from(default))
            }
            (None, None) => None,
        };
        let Some(subtype) = code.and_then(|code| subtypes.find(code)) else {
            return;
        };
        for (key, value) in &subtype.default_values {
            object.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }

    pub fn check_new_subtype(
        &self,
        field: &str,
        subtype: &Subtype,
        is_default: bool,
    ) -> Result<(), String> {
        let code = subtype.code;
        match &self.subtypes {
            None if !is_default => {
                return Err("the first subtype of a dataset must set is_default".into());
            }
            Some(existing) if existing.field != field => {
                return Err(format!(
                    "the dataset's subtypes read field '{}', not '{field}'",
                    existing.field
                ));
            }
            Some(existing) if existing.find(i64::from(code)).is_some() => {
                return Err(format!("subtype code {code} is already used"));
            }
            _ => {}
        }
        for (assigned_field, id) in &subtype.domain_assignments {
            if !self.domains.iter().any(|domain| domain.id == *id) {
                return Err(format!(
                    "field '{assigned_field}' is assigned domain {id}, which the dataset does not have"
                ));
            }
        }
        let fields = self.schema.iter().flat_map(|schema| &schema.fields);
        for field in fields {
            let Some(value) = subtype.default_values.get(&field.name) else {
                continue;
            };
            if !value.is_null() && !value_fits(value, &field.field_type) {
                return Err(format!(
                    "default {} for field '{}' is not a {:?} value",
                    text_of(value),
                    field.name,
                    field.field_type
                ));
            }
        }
        Ok(())
    }

    pub fn check(&self, version: &ResolvedVersion) -> Vec<ValidationError> {
        let mut errors = Vec::new();
        if version.operation == VersionOperation::Delete {
            return errors;
        }
        let feature_id = version.feature_id;
        if let Some(schema) = &self.schema {
            errors.extend(schema.validate_properties(feature_id, &version.properties));
        }
        let subtype = self.check_subtype(feature_id, &version.properties, &mut errors);
        self.check_domains(feature_id, &version.properties, subtype, &mut errors);
        if let Some(wkb) = &version.geometry_wkb {
            self.check_geometry(feature_id, wkb, &mut errors);
        }
        errors
    }

    fn check_subtype(
        &self,
        feature_id: Uuid,
        properties: &Value,
        errors: &mut Vec<ValidationError>,
    ) -> Option<&Subtype> {
        let subtypes = self.subtypes.as_ref()?;
        let field = &subtypes.field;
        let violation = |message: String| ValidationError {
            feature_id,
            field: Some(field.clone()),
            rule: "subtype".into(),
            message,
        };
        match properties.get(field).filter(|value| !value.is_null()) {
            None if subtypes.default_code.is_none() => {
                errors.push(violation(format!(
                    "field '{field}' is empty and the dataset has no default subtype"
                )));
                None
            }
            None => {
                errors.push(violation(format!("field '{field}' is empty")));
                None
            }
            Some(value) => {
                let subtype = value.as_i64().and_then(|code| subtypes.find(code));
                if subtype.is_none() {
                    errors.push(violation(format!(
                        "field '{field}' value {} is not a subtype code",
                        text_of(value)
                    )));
                }
                subtype
            }
        }
    }

    fn check_domains(
        &self,
        feature_id: Uuid,
        properties: &Value,
        subtype: Option<&Subtype>,
        errors: &mut Vec<ValidationError>,
    ) {
        enum DomainReference<'a> {
            Name(&'a str),
            Id(Uuid),
        }
        let mut field_domains: BTreeMap<&str, DomainReference> = BTreeMap::new();
        for field in self.schema.iter().flat_map(|schema| &schema.fields) {
            if let Some(name) = &field.domain {
                field_domains.insert(&field.name, DomainReference::Name(name));
            }
        }
        for (field, id) in subtype
            .iter()
            .flat_map(|subtype| &subtype.domain_assignments)
        {
            field_domains.insert(field, DomainReference::Id(*id));
        }
        for (field, reference) in field_domains {
            let Some(value) = properties.get(field).filter(|value| !value.is_null()) else {
                continue;
            };
            let (domain, missing) = match reference {
                DomainReference::Name(name) => (
                    self.domains.iter().find(|domain| domain.name == name),
                    name.to_string(),
                ),
                DomainReference::Id(id) => (
                    self.domains.iter().find(|domain| domain.id == id),
                    id.to_string(),
                ),
            };
            let message = match domain {
                None => format!(
                    "field '{field}' names domain {missing}, which the dataset does not have"
                ),
                Some(domain) if !domain.admits(value) => format!(
                    "field '{field}' value {} is not in domain '{}'",
                    text_of(value),
                    domain.name
                ),
                Some(_) => continue,
            };
            errors.push(ValidationError {
                feature_id,
                field: Some(field.to_string()),
                rule: "domain".into(),
                message,
            });
        }
    }

    fn check_geometry(&self, feature_id: Uuid, wkb: &[u8], errors: &mut Vec<ValidationError>) {
        let violation = |rule: &str, message: String| ValidationError {
            feature_id,
            field: None,
            rule: rule.into(),
            message,
        };
        let shape = match wkb_shape(wkb) {
            Ok(shape) => shape,
            Err(e) => {
                errors.push(violation("geometry_type", e.to_string()));
                return;
            }
        };
        let allowed_types = self
            .schema
            .as_ref()
            .map(|schema| schema.geometry_rules.allowed_types.as_slice())
            .unwrap_or_default();
        let accepted = shape.kind.is_some_and(|kind| {
            in_family(kind, self.geometry_type)
                && (allowed_types.is_empty()
                    || allowed_types
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(kind.name())))
        });
        if !accepted {
            let kind = shape.kind.map_or("a curve or surface", WkbKind::name);
            errors.push(violation(
                "geometry_type",
                format!(
                    "geometry is {kind}, and the dataset takes {:?}{}",
                    self.geometry_type,
                    if allowed_types.is_empty() {
                        String::new()
                    } else {
                        format!(" limited to {}", allowed_types.join(", "))
                    }
                ),
            ));
        }
        let Some(rules) = self.schema.as_ref().map(|schema| &schema.geometry_rules) else {
            return;
        };
        if let (Some(bounds), Some([min_x, min_y, max_x, max_y])) = (&rules.bounds, shape.bbox)
            && (min_x < bounds.min_x
                || min_y < bounds.min_y
                || max_x > bounds.max_x
                || max_y > bounds.max_y)
        {
            errors.push(violation(
                "bounds",
                format!(
                    "geometry extent {min_x} {min_y} {max_x} {max_y} is outside {} {} {} {}",
                    bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y
                ),
            ));
        }
        if let Some(max_vertices) = rules.max_vertices
            && shape.vertex_count > max_vertices
        {
            errors.push(violation(
                "max_vertices",
                format!(
                    "geometry has {} vertices, above the limit of {max_vertices}",
                    shape.vertex_count
                ),
            ));
        }
    }
}

fn in_family(kind: WkbKind, geometry_type: GeometryType) -> bool {
    match geometry_type {
        GeometryType::Point => kind == WkbKind::Point,
        GeometryType::MultiPoint => kind == WkbKind::MultiPoint,
        GeometryType::LineString | GeometryType::MultiLineString => {
            matches!(kind, WkbKind::LineString | WkbKind::MultiLineString)
        }
        GeometryType::Polygon | GeometryType::MultiPolygon => {
            matches!(kind, WkbKind::Polygon | WkbKind::MultiPolygon)
        }
        GeometryType::GeometryCollection => kind == WkbKind::GeometryCollection,
        GeometryType::Geometry => true,
    }
}
