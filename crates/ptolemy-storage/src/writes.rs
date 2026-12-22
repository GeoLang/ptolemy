// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! The writes that used to be raw SQL inside `ptolemy-api` handlers.
//!
//! Every method here takes a [`WriteGrant`] and takes the id it writes under
//! from that grant, never from its own arguments. Only the write ladder mints a
//! grant, so a handler cannot reach one of these without having been through it,
//! and cannot aim it at a target other than the one that was checked.
//!
//! They sit together rather than beside the reads of the same tables because
//! this is the crate's whole guarded write surface, and it is easier to audit as
//! one list than as forty methods scattered by feature.

use ptolemy_core::event::{Event, Webhook};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::grant::WriteGrant;
use crate::postgres::{PgStore, StoreError};
use crate::topology::{Scope, check_rule, validate_topology_rule};
use crate::write_rules::{
    BranchViolation, check_stored_features, dataset_write_rules, stored_features_conflict,
};
use ptolemy_core::schema::{Domain, DomainConstraint, Subtype};
use ptolemy_core::topology::{TopologyRule, TopologyRuleBody};

// ─── Relationships ──────────────────────────────────────────────────

/// A relationship class spans two datasets, so it takes a grant on each. The
/// ids come from the grants, which is what makes "both sides were checked" a
/// property of the call rather than of the handler remembering to pass the same
/// ids twice.
pub struct RelationshipClassInput<'a> {
    pub name: &'a str,
    pub origin_foreign_key: &'a str,
    pub cardinality: &'a str,
    pub forward_label: &'a str,
    pub backward_label: &'a str,
    pub is_composite: bool,
}

impl PgStore {
    pub async fn create_relationship_class(
        &self,
        origin: &WriteGrant,
        destination: &WriteGrant,
        input: &RelationshipClassInput<'_>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO relationship_classes
                (id, name, origin_dataset_id, destination_dataset_id, origin_foreign_key, cardinality, forward_label, backward_label, is_composite)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(id)
        .bind(input.name)
        .bind(origin.id())
        .bind(destination.id())
        .bind(input.origin_foreign_key)
        .bind(input.cardinality)
        .bind(input.forward_label)
        .bind(input.backward_label)
        .bind(input.is_composite)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn delete_relationship_class(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM relationship_classes WHERE id = $1")
            .bind(grant.id())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// `grant` is on the relationship class, which is what the route names and
    /// what the ladder resolved to its two datasets.
    pub async fn create_relationship_record(
        &self,
        grant: &WriteGrant,
        origin_feature_id: Uuid,
        destination_feature_id: Uuid,
        properties: &Value,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO relationship_records (id, relationship_class_id, origin_feature_id, destination_feature_id, properties)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(grant.id())
        .bind(origin_feature_id)
        .bind(destination_feature_id)
        .bind(properties)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn delete_relationship_record(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM relationship_records WHERE id = $1")
            .bind(grant.id())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

// ─── Cartography ────────────────────────────────────────────────────

pub struct SymbologyRuleInput<'a> {
    pub name: &'a str,
    pub min_scale: Option<f64>,
    pub max_scale: Option<f64>,
    pub filter_expression: Option<&'a str>,
    pub symbol: &'a Value,
    pub priority: i32,
}

/// Only the fields the update route has ever applied. `min_scale` and
/// `max_scale` are accepted in the request body and silently ignored, which is
/// what the handler did before this moved; changing it would change behaviour.
pub struct SymbologyRulePatch<'a> {
    pub symbol: Option<&'a Value>,
    pub filter_expression: Option<&'a str>,
    pub priority: Option<i32>,
}

pub struct LabelRuleInput<'a> {
    pub name: &'a str,
    pub min_scale: Option<f64>,
    pub max_scale: Option<f64>,
    pub field_expression: &'a str,
    pub placement: &'a Value,
    pub font: &'a Value,
    pub priority: i32,
}

pub struct LabelRulePatch<'a> {
    pub field_expression: Option<&'a str>,
    pub placement: Option<&'a Value>,
    pub font: Option<&'a Value>,
    pub priority: Option<i32>,
}

impl PgStore {
    /// `grant` is on the dataset the rule belongs to.
    pub async fn create_symbology_rule(
        &self,
        grant: &WriteGrant,
        input: &SymbologyRuleInput<'_>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO symbology_rules (id, dataset_id, name, min_scale, max_scale, filter_expression, symbol, priority)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(grant.id())
        .bind(input.name)
        .bind(input.min_scale)
        .bind(input.max_scale)
        .bind(input.filter_expression)
        .bind(input.symbol)
        .bind(input.priority)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// One statement per set field rather than one with COALESCE: a JSON `null`
    /// symbol is a value the caller can mean, and COALESCE cannot tell it from
    /// "leave this alone".
    pub async fn update_symbology_rule(
        &self,
        grant: &WriteGrant,
        patch: &SymbologyRulePatch<'_>,
    ) -> Result<(), StoreError> {
        if let Some(symbol) = patch.symbol {
            sqlx::query("UPDATE symbology_rules SET symbol = $2 WHERE id = $1")
                .bind(grant.id())
                .bind(symbol)
                .execute(&self.pool)
                .await?;
        }
        if let Some(expr) = patch.filter_expression {
            sqlx::query("UPDATE symbology_rules SET filter_expression = $2 WHERE id = $1")
                .bind(grant.id())
                .bind(expr)
                .execute(&self.pool)
                .await?;
        }
        if let Some(priority) = patch.priority {
            sqlx::query("UPDATE symbology_rules SET priority = $2 WHERE id = $1")
                .bind(grant.id())
                .bind(priority)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    pub async fn delete_symbology_rule(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM symbology_rules WHERE id = $1")
            .bind(grant.id())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// `grant` is on the dataset the rule belongs to.
    pub async fn create_label_rule(
        &self,
        grant: &WriteGrant,
        input: &LabelRuleInput<'_>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO label_rules (id, dataset_id, name, min_scale, max_scale, field_expression, placement, font, priority)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(id)
        .bind(grant.id())
        .bind(input.name)
        .bind(input.min_scale)
        .bind(input.max_scale)
        .bind(input.field_expression)
        .bind(input.placement)
        .bind(input.font)
        .bind(input.priority)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn update_label_rule(
        &self,
        grant: &WriteGrant,
        patch: &LabelRulePatch<'_>,
    ) -> Result<(), StoreError> {
        if let Some(expr) = patch.field_expression {
            sqlx::query("UPDATE label_rules SET field_expression = $2 WHERE id = $1")
                .bind(grant.id())
                .bind(expr)
                .execute(&self.pool)
                .await?;
        }
        if let Some(placement) = patch.placement {
            sqlx::query("UPDATE label_rules SET placement = $2 WHERE id = $1")
                .bind(grant.id())
                .bind(placement)
                .execute(&self.pool)
                .await?;
        }
        if let Some(font) = patch.font {
            sqlx::query("UPDATE label_rules SET font = $2 WHERE id = $1")
                .bind(grant.id())
                .bind(font)
                .execute(&self.pool)
                .await?;
        }
        if let Some(priority) = patch.priority {
            sqlx::query("UPDATE label_rules SET priority = $2 WHERE id = $1")
                .bind(grant.id())
                .bind(priority)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    pub async fn delete_label_rule(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM label_rules WHERE id = $1")
            .bind(grant.id())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

// ─── Domains, subtypes and attribute rules ──────────────────────────

pub struct SubtypeInput<'a> {
    pub subtype_field: &'a str,
    pub subtype: &'a Subtype,
    pub is_default: bool,
}

impl PgStore {
    /// `grant` is on the dataset the domain belongs to.
    pub async fn create_domain(
        &self,
        grant: &WriteGrant,
        domain: &Domain,
    ) -> Result<(), StoreError> {
        let (coded_values, range, date_range) = match &domain.constraint {
            DomainConstraint::Coded(values) => (Some(serde_json::json!(values)), None, None),
            DomainConstraint::Range { min, max } => (None, Some((*min, *max)), None),
            DomainConstraint::DateRange { min, max } => (None, None, Some((*min, *max))),
        };
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO domains (id, dataset_id, name, domain_type, field_type, coded_values,
                                  range_min, range_max, range_min_date, range_max_date)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (dataset_id, name) DO NOTHING
             RETURNING id",
        )
        .bind(domain.id)
        .bind(grant.id())
        .bind(&domain.name)
        .bind(if coded_values.is_some() {
            "coded_value"
        } else {
            "range"
        })
        .bind(domain.field_type.as_str())
        .bind(coded_values)
        .bind(range.map(|(min, _)| min))
        .bind(range.map(|(_, max)| max))
        .bind(date_range.map(|(min, _)| min))
        .bind(date_range.map(|(_, max)| max))
        .fetch_optional(&self.pool)
        .await?;
        match inserted {
            Some(_) => Ok(()),
            None => Err(StoreError::AlreadyExists(format!(
                "the dataset already has a domain named '{}'",
                domain.name
            ))),
        }
    }

    pub async fn delete_domain(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let in_use: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM dataset_schemas s, jsonb_array_elements(s.fields) f
                  WHERE s.dataset_id = d.dataset_id AND f->>'domain' = d.name
             ) OR EXISTS (
                 SELECT 1 FROM subtypes st, jsonb_each_text(st.domain_assignments) a
                  WHERE st.dataset_id = d.dataset_id AND a.value = d.id::text
             )
             FROM domains d WHERE d.id = $1 FOR UPDATE OF d",
        )
        .bind(grant.id())
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(false);
        if in_use {
            return Err(StoreError::Conflict(
                "a field or a subtype of the dataset uses this domain".into(),
            ));
        }
        sqlx::query("DELETE FROM domains WHERE id = $1")
            .bind(grant.id())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `grant` is on the dataset the subtype belongs to.
    pub async fn create_subtype(
        &self,
        grant: &WriteGrant,
        input: &SubtypeInput<'_>,
    ) -> Result<Uuid, StoreError> {
        let dataset_id = grant.id();
        let mut tx = self.pool.begin().await?;
        // without this lock, concurrent create_subtype calls both see no subtypes and both skip is_default
        sqlx::query("SELECT id FROM datasets WHERE id = $1 FOR UPDATE")
            .bind(dataset_id)
            .fetch_one(&mut *tx)
            .await?;
        dataset_write_rules(&mut tx, dataset_id)
            .await?
            .check_new_subtype(input.subtype_field, input.subtype, input.is_default)
            .map_err(StoreError::Conflict)?;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO subtypes (id, dataset_id, subtype_field, name, code, default_values, domain_assignments)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(dataset_id)
        .bind(input.subtype_field)
        .bind(&input.subtype.name)
        .bind(input.subtype.code)
        .bind(Value::Object(input.subtype.default_values.clone()))
        .bind(serde_json::json!(input.subtype.domain_assignments))
        .execute(&mut *tx)
        .await?;
        if input.is_default {
            sqlx::query("UPDATE datasets SET default_subtype_code = $2 WHERE id = $1")
                .bind(dataset_id)
                .bind(input.subtype.code)
                .execute(&mut *tx)
                .await?;
        }
        let violations = check_stored_features(&mut tx, dataset_id).await?;
        if !violations.is_empty() {
            return Err(stored_features_conflict(&violations));
        }
        tx.commit().await?;
        Ok(id)
    }

    pub async fn delete_subtype(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let Some(row) = sqlx::query(
            "SELECT s.dataset_id, s.code = d.default_subtype_code AS is_default,
                    (SELECT count(*) FROM subtypes o WHERE o.dataset_id = s.dataset_id) AS count
             FROM subtypes s JOIN datasets d ON d.id = s.dataset_id
             WHERE s.id = $1 FOR UPDATE OF d",
        )
        .bind(grant.id())
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(());
        };
        let dataset_id: Uuid = row.get("dataset_id");
        let is_default = row.get::<Option<bool>, _>("is_default").unwrap_or(false);
        let count: i64 = row.get("count");
        if is_default && count > 1 {
            return Err(StoreError::Conflict(
                "the default subtype cannot be deleted while the dataset has other subtypes".into(),
            ));
        }
        sqlx::query("DELETE FROM subtypes WHERE id = $1")
            .bind(grant.id())
            .execute(&mut *tx)
            .await?;
        if count == 1 {
            sqlx::query("UPDATE datasets SET default_subtype_code = NULL WHERE id = $1")
                .bind(dataset_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

// ─── Catalog: tags and metadata ─────────────────────────────────────

pub struct DatasetMetadataInput<'a> {
    pub description: &'a str,
    pub source: Option<&'a str>,
    pub license: Option<&'a str>,
    pub license_url: Option<&'a str>,
    pub attribution: Option<&'a str>,
    pub keywords: &'a [String],
}

const LISTING_NEEDS_CREDITS: &str =
    "a published dataset needs a license, a license_url and an attribution in its metadata";

fn has_listing_credits(
    license: Option<&str>,
    license_url: Option<&str>,
    attribution: Option<&str>,
) -> bool {
    [license, license_url, attribution]
        .iter()
        .all(|credit| credit.is_some_and(|text| !text.trim().is_empty()))
}

impl PgStore {
    async fn ensure_dataset_exists(&self, dataset_id: Uuid) -> Result<(), StoreError> {
        sqlx::query("SELECT 1 FROM datasets WHERE id = $1")
            .bind(dataset_id)
            .fetch_optional(&self.pool)
            .await?
            // visibility_middleware answers a private id with these same words
            .ok_or_else(|| StoreError::NotFound("not found".into()))?;
        Ok(())
    }

    pub async fn add_dataset_tag(&self, grant: &WriteGrant, tag: &str) -> Result<(), StoreError> {
        self.ensure_dataset_exists(grant.id()).await?;
        sqlx::query(
            "INSERT INTO dataset_tags (dataset_id, tag) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(grant.id())
        .bind(tag)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// `tag` is free text out of the path, so it can be anything; the dataset it
    /// is deleted from comes from the grant and cannot be.
    pub async fn remove_dataset_tag(
        &self,
        grant: &WriteGrant,
        tag: &str,
    ) -> Result<(), StoreError> {
        self.ensure_dataset_exists(grant.id()).await?;
        sqlx::query("DELETE FROM dataset_tags WHERE dataset_id = $1 AND tag = $2")
            .bind(grant.id())
            .bind(tag)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_dataset_metadata(
        &self,
        grant: &WriteGrant,
        input: &DatasetMetadataInput<'_>,
    ) -> Result<(), StoreError> {
        self.ensure_dataset_exists(grant.id()).await?;
        let mut tx = self.pool.begin().await?;
        let published: Option<bool> = sqlx::query_scalar(
            "SELECT version IS NOT NULL FROM dataset_metadata WHERE dataset_id = $1 FOR UPDATE",
        )
        .bind(grant.id())
        .fetch_optional(&mut *tx)
        .await?;
        if published == Some(true)
            && !has_listing_credits(input.license, input.license_url, input.attribution)
        {
            return Err(StoreError::Conflict(LISTING_NEEDS_CREDITS.into()));
        }
        sqlx::query(
            "INSERT INTO dataset_metadata (dataset_id, description, source, license, license_url, attribution, keywords, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, now())
             ON CONFLICT (dataset_id) DO UPDATE SET
                description = $2, source = $3, license = $4, license_url = $5, attribution = $6, keywords = $7, updated_at = now()",
        )
        .bind(grant.id())
        .bind(input.description)
        .bind(input.source)
        .bind(input.license)
        .bind(input.license_url)
        .bind(input.attribution)
        .bind(input.keywords)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn publish_dataset(
        &self,
        grant: &WriteGrant,
        version: &str,
    ) -> Result<(), StoreError> {
        let version = version.trim();
        if version.is_empty() {
            return Err(StoreError::Invalid("version must not be blank".into()));
        }
        self.ensure_dataset_exists(grant.id()).await?;
        let mut tx = self.pool.begin().await?;
        let credits = sqlx::query(
            "SELECT license, license_url, attribution FROM dataset_metadata
              WHERE dataset_id = $1 FOR UPDATE",
        )
        .bind(grant.id())
        .fetch_optional(&mut *tx)
        .await?;
        if !credits.is_some_and(|row| {
            has_listing_credits(
                row.get("license"),
                row.get("license_url"),
                row.get("attribution"),
            )
        }) {
            return Err(StoreError::Invalid(LISTING_NEEDS_CREDITS.into()));
        }
        let main_branch: Uuid =
            sqlx::query_scalar("SELECT id FROM branches WHERE dataset_id = $1 AND name = 'main'")
                .bind(grant.id())
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| StoreError::Invalid("the dataset has no main branch".into()))?;

        let changesets: Vec<Uuid> = sqlx::query_scalar(
            "WITH RECURSIVE chain AS (
                 SELECT c.id, c.parent_id, 0 AS depth FROM changesets c
                   JOIN branches b ON b.head = c.id WHERE b.id = $1
               UNION ALL
                 SELECT c.id, c.parent_id, ch.depth + 1 FROM changesets c
                   JOIN chain ch ON ch.parent_id = c.id
             )
             SELECT id FROM chain ORDER BY depth",
        )
        .bind(main_branch)
        .fetch_all(&mut *tx)
        .await?;
        // postgres sorts every column of the inner select, so box3d replaces the whole geometry there
        let measured = sqlx::query(
            "SELECT count(*) AS feature_count,
                    min(ST_XMin(box)) AS west, min(ST_YMin(box)) AS south,
                    max(ST_XMax(box)) AS east, max(ST_YMax(box)) AS north
               FROM (SELECT DISTINCT ON (feature_id) operation, box3d(geometry) AS box
                       FROM feature_versions WHERE changeset_id = ANY($1)
                      ORDER BY feature_id, created_at DESC, id DESC) latest
              WHERE operation <> 'delete'",
        )
        .bind(&changesets)
        .fetch_one(&mut *tx)
        .await?;
        let (Some(west), Some(south), Some(east), Some(north)) = (
            measured.get::<Option<f64>, _>("west"),
            measured.get::<Option<f64>, _>("south"),
            measured.get::<Option<f64>, _>("east"),
            measured.get::<Option<f64>, _>("north"),
        ) else {
            return Err(StoreError::Invalid(
                "the main branch has no features with a geometry".into(),
            ));
        };
        if west < -180.0 || east > 180.0 || south < -90.0 || north > 90.0 {
            return Err(StoreError::Invalid(format!(
                "the features extend to {west},{south},{east},{north}, which is not longitude and latitude"
            )));
        }

        sqlx::query(
            "UPDATE dataset_metadata
                SET version = $2, version_changeset_id = $3, published_at = now(),
                    feature_count = $4, coverage = ST_MakeEnvelope($5, $6, $7, $8, 4326)
              WHERE dataset_id = $1",
        )
        .bind(grant.id())
        .bind(version)
        .bind(changesets[0])
        .bind(measured.get::<i64, _>("feature_count"))
        .bind(west)
        .bind(south)
        .bind(east)
        .bind(north)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn unpublish_dataset(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        self.ensure_dataset_exists(grant.id()).await?;
        sqlx::query(
            "UPDATE dataset_metadata
                SET version = NULL, version_changeset_id = NULL, published_at = NULL,
                    feature_count = NULL, coverage = NULL
              WHERE dataset_id = $1",
        )
        .bind(grant.id())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

// ─── Networks ───────────────────────────────────────────────────────

impl PgStore {
    /// `grant` is on the dataset the network belongs to.
    pub async fn create_network(
        &self,
        grant: &WriteGrant,
        name: &str,
        network_type: &str,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO networks (id, dataset_id, name, network_type) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(grant.id())
        .bind(name)
        .bind(network_type)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// `grant` is on the network, which the ladder resolved to its dataset.
    pub async fn add_network_junction(
        &self,
        grant: &WriteGrant,
        feature_id: Option<Uuid>,
        lng: f64,
        lat: f64,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO network_junctions (id, network_id, feature_id, geometry)
             VALUES ($1, $2, $3, ST_SetSRID(ST_MakePoint($4, $5), 4326))",
        )
        .bind(id)
        .bind(grant.id())
        .bind(feature_id)
        .bind(lng)
        .bind(lat)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// `grant` is on the network, which the ladder resolved to its dataset.
    pub async fn add_network_edge(
        &self,
        grant: &WriteGrant,
        feature_id: Uuid,
        from_junction: Option<Uuid>,
        to_junction: Option<Uuid>,
        cost: f64,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO network_edges (id, network_id, feature_id, from_junction, to_junction, cost)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(grant.id())
        .bind(feature_id)
        .bind(from_junction)
        .bind(to_junction)
        .bind(cost)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }
}

// ─── Linear referencing ─────────────────────────────────────────────

pub struct RouteEventInput<'a> {
    pub event_type: &'a str,
    pub from_measure: f64,
    /// `Some` makes it a linear event located between the two measures, `None` a
    /// point event located at the one.
    pub to_measure: Option<f64>,
    pub properties: &'a Value,
}

impl PgStore {
    /// `grant` is on the dataset the route belongs to.
    pub async fn create_route(
        &self,
        grant: &WriteGrant,
        name: &str,
        geometry_wkb: &[u8],
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        // ST_AddMeasure spaces measures by degrees, which are not equal lengths in metres
        let inserted = sqlx::query(
            "WITH steps AS (
                 SELECT path[1] AS vertex_number, geom AS vertex,
                        ST_Distance(
                            lag(geom::geography) OVER (ORDER BY path[1]),
                            geom::geography
                        ) AS step
                 FROM ST_DumpPoints(ST_GeomFromWKB($4, 4326))
             ), measures AS (
                 SELECT vertex_number, vertex,
                        COALESCE(SUM(step) OVER (ORDER BY vertex_number), 0) AS measure
                 FROM steps
             ), measured AS (
                 SELECT ST_SetSRID(
                            ST_MakeLine(
                                ST_MakePointM(ST_X(vertex), ST_Y(vertex), measure)
                                ORDER BY vertex_number
                            ),
                            4326
                        ) AS geometry,
                        max(measure) AS total_length
                 FROM measures
             )
             INSERT INTO routes (id, dataset_id, name, geometry, total_length)
             SELECT $1, $2, $3, geometry, total_length
             FROM measured
             WHERE total_length > 0
               AND ST_GeometryType(ST_GeomFromWKB($4, 4326)) = 'ST_LineString'",
        )
        .bind(id)
        .bind(grant.id())
        .bind(name)
        .bind(geometry_wkb)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if inserted == 0 {
            return Err(StoreError::Conflict(
                "a route needs a LineString geometry longer than 0 m".into(),
            ));
        }
        Ok(id)
    }

    /// `grant` is on the route, which the ladder resolved to its dataset. The
    /// event's geometry is derived from that same route, so it cannot be placed
    /// on one the caller was not checked against.
    pub async fn create_route_event(
        &self,
        grant: &WriteGrant,
        input: &RouteEventInput<'_>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        match input.to_measure {
            Some(to_measure) => {
                sqlx::query(
                    "INSERT INTO route_events (id, route_id, event_type, from_measure, to_measure, properties, geometry)
                     SELECT $1, $2, $3, $4, $5, $6,
                            ST_Force2D(ST_LocateBetween(r.geometry, $4, $5))
                     FROM routes r WHERE r.id = $2",
                )
                .bind(id)
                .bind(grant.id())
                .bind(input.event_type)
                .bind(input.from_measure)
                .bind(to_measure)
                .bind(input.properties)
                .execute(&self.pool)
                .await?;
            }
            None => {
                sqlx::query(
                    "INSERT INTO route_events (id, route_id, event_type, from_measure, properties, geometry)
                     SELECT $1, $2, $3, $4, $5,
                            ST_Force2D(ST_LocateAlong(r.geometry, $4))
                     FROM routes r WHERE r.id = $2",
                )
                .bind(id)
                .bind(grant.id())
                .bind(input.event_type)
                .bind(input.from_measure)
                .bind(input.properties)
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(id)
    }
}

// ─── Raster and point cloud catalogs ────────────────────────────────

pub struct RasterCatalogInput<'a> {
    pub name: &'a str,
    pub srid: i32,
    pub pixel_type: &'a str,
    pub num_bands: i32,
}

pub struct RasterTileInput<'a> {
    pub bounds_wkb: &'a [u8],
    pub zoom_level: i32,
    pub rast: &'a [u8],
}

pub struct PointCloudPatchInput<'a> {
    pub bounds_wkb: &'a [u8],
    pub num_points: i32,
    pub patch: &'a [u8],
}

impl PgStore {
    /// `grant` is on the dataset the catalog hangs off.
    pub async fn create_raster_catalog(
        &self,
        grant: &WriteGrant,
        input: &RasterCatalogInput<'_>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO raster_catalogs (id, dataset_id, name, srid, pixel_type, num_bands)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(grant.id())
        .bind(input.name)
        .bind(input.srid)
        .bind(input.pixel_type)
        .bind(input.num_bands)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// `grant` is on the catalog, which the ladder resolved to its dataset.
    pub async fn upload_raster_tile(
        &self,
        grant: &WriteGrant,
        input: &RasterTileInput<'_>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO raster_tiles (id, catalog_id, bounds, zoom_level, rast)
             VALUES ($1, $2, ST_GeomFromWKB($3, 4326), $4, ST_RastFromWKB($5))",
        )
        .bind(id)
        .bind(grant.id())
        .bind(input.bounds_wkb)
        .bind(input.zoom_level)
        .bind(input.rast)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// `grant` is on the dataset the catalog hangs off.
    pub async fn create_pointcloud_catalog(
        &self,
        grant: &WriteGrant,
        name: &str,
        srid: i32,
        schema_xml: Option<&str>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO pointcloud_catalogs (id, dataset_id, name, srid, schema_xml)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(grant.id())
        .bind(name)
        .bind(srid)
        .bind(schema_xml)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// `grant` is on the catalog, which the ladder resolved to its dataset.
    pub async fn add_pointcloud_patch(
        &self,
        grant: &WriteGrant,
        input: &PointCloudPatchInput<'_>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO pointcloud_patches (id, catalog_id, bounds, num_points, pa)
             VALUES ($1, $2, ST_GeomFromWKB($3, 4326), $4, $5::pcpatch)",
        )
        .bind(id)
        .bind(grant.id())
        .bind(input.bounds_wkb)
        .bind(input.num_points)
        .bind(input.patch)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }
}

// ─── Trajectories ───────────────────────────────────────────────────

/// Migration 015 only gives `trajectories` the MobilityDB column types where the
/// extension is installed, so the trip goes in as one of two different things.
pub enum TrajectoryTrip<'a> {
    /// A `tgeompoint` literal, which the query also derives the period from.
    MobilityDb(&'a str),
    /// The raw point array, with the period derived from its timestamps.
    Jsonb(&'a Value),
}

impl PgStore {
    /// `grant` is on the dataset the trajectory belongs to.
    pub async fn create_trajectory(
        &self,
        grant: &WriteGrant,
        name: &str,
        trip: &TrajectoryTrip<'_>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        match trip {
            TrajectoryTrip::MobilityDb(literal) => {
                sqlx::query(
                    "INSERT INTO trajectories (id, dataset_id, name, trip, period)
                     VALUES ($1, $2, $3, $4::tgeompoint, period($4::tgeompoint))",
                )
                .bind(id)
                .bind(grant.id())
                .bind(name)
                .bind(*literal)
                .execute(&self.pool)
                .await?;
            }
            TrajectoryTrip::Jsonb(points) => {
                sqlx::query(
                    "INSERT INTO trajectories (id, dataset_id, name, trip, period)
                     SELECT $1, $2, $3, $4,
                            tstzrange(min((e->>'timestamp')::timestamptz),
                                      max((e->>'timestamp')::timestamptz), '[]')
                     FROM jsonb_array_elements($4) e",
                )
                .bind(id)
                .bind(grant.id())
                .bind(name)
                .bind(*points)
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(id)
    }
}

// ─── Branch-wide rewrites ───────────────────────────────────────────

impl PgStore {
    /// `grant` is on the branch whose feature versions get an H3 cell.
    pub async fn index_branch_features_h3(
        &self,
        grant: &WriteGrant,
        resolution: i32,
    ) -> Result<u64, StoreError> {
        let result = sqlx::query(
            "UPDATE feature_versions fv
             SET h3_index = h3_lat_lng_to_cell(ST_Centroid(fv.geometry), $2)
             FROM changesets c
             WHERE fv.changeset_id = c.id
               AND c.branch_id = $1
               AND fv.geometry IS NOT NULL",
        )
        .bind(grant.id())
        .bind(resolution)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// `grant` is on the branch whose feature versions get an embedding.
    ///
    /// `fields` names property keys, and they are interpolated into the
    /// statement because a JSON key cannot be a bind parameter. Each one is
    /// quote-doubled before it goes into a single-quoted literal, which is the
    /// whole escape needed while `standard_conforming_strings` is on — Postgres
    /// has defaulted to on since 9.1 and nothing here turns it off.
    pub async fn embed_branch_features(
        &self,
        grant: &WriteGrant,
        fields: &[String],
    ) -> Result<u64, StoreError> {
        let fields_expr = fields
            .iter()
            .map(|f| format!("COALESCE(fv.properties->>'{}', '')", f.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(" || ' ' || ");

        let props_expr = if fields_expr.is_empty() {
            "fv.properties::text".to_string()
        } else {
            fields_expr
        };

        let query = format!(
            "UPDATE feature_versions fv
             SET embedding = (
                SELECT array_agg(v)::vector(256)
                FROM (
                    SELECT (get_byte(digest(({props}) || i::text, 'sha256'), i % 32)::float / 255.0) as v
                    FROM generate_series(0, 255) as i
                ) sub
             )
             FROM changesets c
             WHERE fv.changeset_id = c.id
               AND c.branch_id = $1
               AND fv.properties IS NOT NULL",
            props = props_expr,
        );

        let result = sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(grant.id())
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }
}

// ─── Webhooks ───────────────────────────────────────────────────────

pub struct WebhookInput<'a> {
    pub url: &'a str,
    pub events: &'a [String],
    pub secret: Option<&'a str>,
}

impl PgStore {
    /// `grant` is on the dataset the subscription belongs to, so a subscription
    /// can only ever be aimed at a dataset the caller was checked against. A
    /// webhook takes dataset content to a url of the subscriber's choosing, which
    /// is why it is not enough for the route to be the only guard.
    pub async fn create_webhook(
        &self,
        grant: &WriteGrant,
        input: &WebhookInput<'_>,
    ) -> Result<Webhook, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO webhooks (id, dataset_id, url, events, secret, active)
             VALUES ($1, $2, $3, $4, $5, TRUE)",
        )
        .bind(id)
        .bind(grant.id())
        .bind(input.url)
        .bind(input.events)
        .bind(input.secret)
        .execute(&self.pool)
        .await?;
        Ok(Webhook {
            id,
            dataset_id: grant.id(),
            url: input.url.to_string(),
            events: input.events.to_vec(),
            secret: input.secret.map(str::to_owned),
            active: true,
        })
    }

    /// `grant` is on the webhook itself, which the ladder resolved to its
    /// dataset.
    pub async fn delete_webhook(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM webhooks WHERE id = $1")
            .bind(grant.id())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// A caller-emitted event, queued to the dataset's subscriptions like one the
    /// store raises itself. `grant` is on the dataset, and the event type is
    /// whatever the caller named: this is the custom-event door, and a
    /// subscription filter is matched against it as-is.
    pub async fn emit_event(
        &self,
        grant: &WriteGrant,
        event_type: &str,
        payload: &Value,
    ) -> Result<Event, StoreError> {
        let mut tx = self.pool.begin().await?;
        let id =
            crate::postgres::queue_named_event(&mut tx, grant.id(), event_type, payload).await?;
        let created_at = sqlx::query("SELECT created_at FROM events WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
            .get("created_at");
        tx.commit().await?;
        Ok(Event {
            id,
            dataset_id: grant.id(),
            event_type: event_type.to_string(),
            payload: payload.clone(),
            created_at,
        })
    }
}

// ─── Writes with no grant, and why ──────────────────────────────────
//
// None of these has a dataset or branch a caller named, so there is no ladder to
// run and no grant to demand. They live here rather than in `ptolemy-api` so
// that `ci/no-raw-writes.sh` needs no allowlist entry for them and the reason
// each one is ungrantable sits next to its SQL.

/// A delivery the worker has claimed: the row, plus everything the HTTP call
/// needs, read once so the worker holds no transaction while it waits on a
/// receiver. `secret` keys the signature and never leaves the process.
#[derive(Clone)]
pub struct DueDelivery {
    pub webhook_id: Uuid,
    pub event_id: Uuid,
    pub url: String,
    pub secret: Option<String>,
    pub event_type: String,
    pub payload: Value,
    /// Which attempt this is, counting from 1, after the claim bumped it.
    pub attempt: i32,
}

/// Written by hand so `secret` cannot reach a log line through a `{:?}` on the
/// whole struct. It is a signing key: whoever reads it can forge a delivery the
/// subscriber will accept.
impl std::fmt::Debug for DueDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DueDelivery")
            .field("webhook_id", &self.webhook_id)
            .field("event_id", &self.event_id)
            .field("url", &self.url)
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .field("event_type", &self.event_type)
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

impl PgStore {
    /// Record who did what to what. There is no grant because there is no
    /// caller-named target: the row describes a request that has already been
    /// through the ladder, and the audit log is not a resource anyone writes to
    /// by asking.
    ///
    /// `ip_address` is left `None` by the request path on purpose. The only
    /// header a proxy would put it in is caller-settable, and a spoofable value
    /// in an audit column is worse than an empty one.
    pub async fn audit_log(
        &self,
        actor: &str,
        action: &str,
        resource_type: &str,
        resource_id: Option<Uuid>,
        details: &Value,
        ip_address: Option<&str>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO audit_log (id, actor, action, resource_type, resource_id, details, ip_address)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(Uuid::now_v7())
        .bind(actor)
        .bind(action)
        .bind(resource_type)
        .bind(resource_id)
        .bind(details)
        .bind(ip_address)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Take up to `limit` deliveries that are due, and schedule their next
    /// attempt in the same statement.
    ///
    /// Claiming is the scheduling: `attempts` goes up and `next_attempt_at` moves
    /// out by the backoff before the HTTP call happens, so a worker that dies
    /// holding a delivery costs one attempt rather than a stuck row, and two
    /// workers cannot take the same row (`FOR UPDATE SKIP LOCKED`).
    ///
    /// A row at `max_attempts` is never selected again, which is the retry bound.
    /// `backoff_base_secs` is a parameter only so a test can drive the retry
    /// ladder without waiting for it.
    pub async fn claim_due_webhook_deliveries(
        &self,
        max_attempts: i32,
        backoff_base_secs: f64,
        backoff_cap_secs: f64,
        limit: i64,
    ) -> Result<Vec<DueDelivery>, StoreError> {
        let rows = sqlx::query(
            // the `active` test is in `due`, not after the claim: filtering a
            // claimed row out would spend an attempt on a request never made
            "WITH due AS (
                 SELECT d.webhook_id, d.event_id FROM webhook_deliveries d
                  WHERE d.delivered_at IS NULL
                    AND d.attempts < $1
                    AND d.next_attempt_at <= now()
                    AND EXISTS (SELECT 1 FROM webhooks w
                                 WHERE w.id = d.webhook_id AND w.active)
                  ORDER BY d.next_attempt_at
                  LIMIT $4
                  FOR UPDATE SKIP LOCKED
             ),
             claimed AS (
                 UPDATE webhook_deliveries d
                    SET attempts = d.attempts + 1,
                        next_attempt_at = now() + make_interval(
                            secs => least(power(2, d.attempts) * $2, $3))
                   FROM due
                  WHERE d.webhook_id = due.webhook_id AND d.event_id = due.event_id
                  RETURNING d.webhook_id, d.event_id, d.attempts
             )
             SELECT c.webhook_id, c.event_id, c.attempts, w.url, w.secret,
                    e.event_type, e.payload
               FROM claimed c
               JOIN webhooks w ON w.id = c.webhook_id
               JOIN events e ON e.id = c.event_id",
        )
        .bind(max_attempts)
        .bind(backoff_base_secs)
        .bind(backoff_cap_secs)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|row| DueDelivery {
                webhook_id: row.get("webhook_id"),
                event_id: row.get("event_id"),
                url: row.get("url"),
                secret: row.get("secret"),
                event_type: row.get("event_type"),
                payload: row.get("payload"),
                attempt: row.get("attempts"),
            })
            .collect())
    }

    /// Delivered: the row is finished and no later pass looks at it.
    pub async fn mark_webhook_delivered(
        &self,
        webhook_id: Uuid,
        event_id: Uuid,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE webhook_deliveries SET delivered_at = now(), last_error = NULL
              WHERE webhook_id = $1 AND event_id = $2",
        )
        .bind(webhook_id)
        .bind(event_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The attempt failed. The claim already scheduled the retry, so this only
    /// records why, and on the last attempt it is the dead letter's reason.
    pub async fn record_webhook_delivery_failure(
        &self,
        webhook_id: Uuid,
        event_id: Uuid,
        error: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE webhook_deliveries SET last_error = $3
              WHERE webhook_id = $1 AND event_id = $2",
        )
        .bind(webhook_id)
        .bind(event_id)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Delete up to `limit` settled deliveries older than `retention`.
    ///
    /// Settled means nothing will look at the row again: it was delivered, or it
    /// is a dead letter, out of attempts. A row still in the retry ladder is
    /// never touched however old the event is.
    ///
    /// `delivered_at` dates a delivered row. A dead letter is dated by
    /// `next_attempt_at`, which its last attempt pushed past the moment of that
    /// attempt, so it is the first timestamp after the row stopped moving.
    ///
    /// Bounded by `limit` so a sweep never holds a long transaction. Returns how
    /// many went, which is how a caller knows whether to ask again.
    pub async fn delete_settled_webhook_deliveries(
        &self,
        retention: EventRetentionDays,
        max_attempts: i32,
        limit: i64,
    ) -> Result<u64, StoreError> {
        let result = sqlx::query(
            "DELETE FROM webhook_deliveries
              WHERE (webhook_id, event_id) IN (
                  SELECT webhook_id, event_id FROM webhook_deliveries
                   WHERE (delivered_at IS NOT NULL
                          AND delivered_at < now() - make_interval(days => $1))
                      OR (delivered_at IS NULL AND attempts >= $2
                          AND next_attempt_at < now() - make_interval(days => $1))
                   LIMIT $3)",
        )
        .bind(retention.days())
        .bind(max_attempts)
        .bind(limit)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Delete up to `limit` events older than `retention` that no undelivered
    /// delivery still refers to.
    ///
    /// The guard is what keeps this from cutting the ground out from under the
    /// worker: an event with a delivery still waiting to be sent stays, whatever
    /// its age, because `webhook_deliveries.event_id` cascades and deleting the
    /// event would take the pending delivery with it.
    ///
    /// A dead letter also counts as undelivered and pins its event, which is why
    /// [`PgStore::delete_settled_webhook_deliveries`] runs first: with the dead
    /// letter already gone, the event it was pinning comes free in the same
    /// sweep.
    pub async fn delete_unreferenced_events(
        &self,
        retention: EventRetentionDays,
        limit: i64,
    ) -> Result<u64, StoreError> {
        let result = sqlx::query(
            "DELETE FROM events
              WHERE id IN (
                  SELECT e.id FROM events e
                   WHERE e.created_at < now() - make_interval(days => $1)
                     AND NOT EXISTS (SELECT 1 FROM webhook_deliveries d
                                      WHERE d.event_id = e.id
                                        AND d.delivered_at IS NULL)
                   LIMIT $2)",
        )
        .bind(retention.days())
        .bind(limit)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}

/// How long a settled delivery and its event are kept, in days, always at least
/// one.
///
/// A newtype because the two sweeps interpolate it into `now() - interval`: a
/// zero would make that `now()` and take every settled row and every event with
/// it. Turning retention off is [`EventRetentionDays::new`] answering `None`, so
/// the off case cannot reach the SQL as a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventRetentionDays(i32);

impl EventRetentionDays {
    /// `None` for zero or less, which means keep everything.
    pub fn new(days: i32) -> Option<Self> {
        (days > 0).then_some(EventRetentionDays(days))
    }

    pub fn days(&self) -> i32 {
        self.0
    }
}

// ─── Topology rules ─────────────────────────────────────────────────

impl PgStore {
    pub async fn create_topology_rule(
        &self,
        grant: &WriteGrant,
        rule: &TopologyRule,
    ) -> Result<Uuid, StoreError> {
        let rule = TopologyRule {
            dataset_id: grant.id(),
            ..rule.clone()
        };
        let mut tx = self.pool.begin().await?;
        let branch_ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM branches
             WHERE dataset_id = $1 OR (dataset_id = $2 AND name = 'main')
             ORDER BY id FOR UPDATE",
        )
        .bind(rule.dataset_id)
        .bind(rule.covering.map(|covering| covering.dataset_id))
        .fetch_all(&mut *tx)
        .await?;
        validate_topology_rule(&mut tx, &rule).await?;
        let body = TopologyRuleBody::from(&rule);
        let id = Uuid::now_v7();
        let inserted = sqlx::query(
            "INSERT INTO topology_rules (id, dataset_id, rule, subtype_code, covering_dataset_id,
                                         covering_subtype_code, tolerance, tolerance_srid, tolerance_crs_wkt)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(rule.dataset_id)
        .bind(rule.kind.as_str())
        .bind(body.subtype_code)
        .bind(body.covering_dataset_id)
        .bind(body.covering_subtype_code)
        .bind(body.tolerance)
        .bind(body.tolerance_srid)
        .bind(&body.tolerance_crs_wkt)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 0 {
            return Err(StoreError::AlreadyExists(format!(
                "the dataset already has a {} rule on these datasets and subtypes",
                rule.kind.as_str()
            )));
        }
        let dataset_branches: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM branches WHERE dataset_id = $1 AND id = ANY($2) ORDER BY id",
        )
        .bind(rule.dataset_id)
        .bind(&branch_ids)
        .fetch_all(&mut *tx)
        .await?;
        let mut violations = Vec::new();
        for branch_id in dataset_branches {
            for violation in check_rule(&mut tx, &rule, branch_id, Scope::Branch).await? {
                violations.push(BranchViolation {
                    branch_id,
                    violation,
                });
            }
        }
        if !violations.is_empty() {
            return Err(stored_features_conflict(&violations));
        }
        tx.commit().await?;
        Ok(id)
    }

    pub async fn delete_topology_rule(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        let deleted = sqlx::query("DELETE FROM topology_rules WHERE id = $1")
            .bind(grant.id())
            .execute(&self.pool)
            .await?
            .rows_affected();
        if deleted == 0 {
            return Err(StoreError::NotFound(format!(
                "topology rule {}",
                grant.id()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A signing key in a log line is a delivery anyone who reads that log can
    /// forge, so the whole-struct format must not carry it.
    #[test]
    fn the_signing_secret_never_reaches_a_debug_line() {
        let delivery = DueDelivery {
            webhook_id: Uuid::now_v7(),
            event_id: Uuid::now_v7(),
            url: "https://example.test/hook".into(),
            secret: Some("the-signing-key".into()),
            event_type: "commit".into(),
            payload: Value::Null,
            attempt: 1,
        };
        let shown = format!("{delivery:?}");
        assert!(!shown.contains("the-signing-key"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(shown.contains("https://example.test/hook"), "{shown}");
    }

    /// Zero is how retention is turned off, and it must not reach the SQL as a
    /// day count: `now() - interval '0 days'` is `now()`, which would take every
    /// settled row.
    #[test]
    fn retention_off_cannot_become_a_day_count() {
        assert_eq!(EventRetentionDays::new(0), None);
        assert_eq!(EventRetentionDays::new(-1), None);
        assert_eq!(EventRetentionDays::new(30).map(|r| r.days()), Some(30));
        assert_eq!(EventRetentionDays::new(1).map(|r| r.days()), Some(1));
    }
}
