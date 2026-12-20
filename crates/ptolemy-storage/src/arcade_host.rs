// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_arcade::{Answer, Bind, GeometryQuery, Host, Output};
use sqlx::{Connection, PgConnection, Row};

use crate::crs::Projection;

pub(crate) struct ArcadeHost<'a> {
    pub conn: &'a mut PgConnection,
    // None when the dataset's CRS is EPSG:4326, which needs no transform
    pub projection: Option<&'a Projection>,
}

impl ArcadeHost<'_> {
    fn storage_wkb(&self, wkb: Vec<u8>) -> Result<Vec<u8>, String> {
        match self.projection {
            Some(projection) => projection.wkb_in_storage(&wkb),
            None => Ok(wkb),
        }
    }

    fn crs_wkb(&self, wkb: Vec<u8>) -> Result<Vec<u8>, String> {
        match self.projection {
            Some(projection) => projection.wkb_in_crs(&wkb),
            None => Ok(wkb),
        }
    }
}

impl Host for ArcadeHost<'_> {
    async fn run_geometry_query(&mut self, query: GeometryQuery) -> Result<Answer, String> {
        let mut binds = Vec::with_capacity(query.binds.len());
        for bind in query.binds {
            binds.push(match bind {
                Bind::GeodeticGeometry(wkb) => Bind::GeodeticGeometry(self.storage_wkb(wkb)?),
                other => other,
            });
        }
        let sql = format!("SELECT {}", query.select);
        let mut statement = sqlx::query(sqlx::AssertSqlSafe(sql));
        for bind in binds {
            statement = match bind {
                Bind::PlanarGeometry(wkb) | Bind::GeodeticGeometry(wkb) => statement.bind(wkb),
                Bind::Number(n) => statement.bind(n),
                Bind::Text(text) => statement.bind(text),
            };
        }
        // postgres aborts the whole transaction on a failed statement
        let mut savepoint = self.conn.begin().await.map_err(|e| e.to_string())?;
        let row = statement
            .fetch_one(&mut *savepoint)
            .await
            .map_err(|e| e.to_string())?;
        savepoint.commit().await.map_err(|e| e.to_string())?;
        let unreadable = |e: sqlx::Error| e.to_string();
        Ok(match query.output {
            Output::Boolean => row
                .try_get::<Option<bool>, _>(0)
                .map_err(unreadable)?
                .map_or(Answer::Null, Answer::Boolean),
            Output::Number => row
                .try_get::<Option<f64>, _>(0)
                .map_err(unreadable)?
                .map_or(Answer::Null, Answer::Number),
            Output::Text => row
                .try_get::<Option<String>, _>(0)
                .map_err(unreadable)?
                .map_or(Answer::Null, Answer::Text),
            Output::PlanarGeometry => row
                .try_get::<Option<Vec<u8>>, _>(0)
                .map_err(unreadable)?
                .map_or(Answer::Null, Answer::Geometry),
            Output::GeodeticGeometry => {
                match row.try_get::<Option<Vec<u8>>, _>(0).map_err(unreadable)? {
                    Some(wkb) => Answer::Geometry(self.crs_wkb(wkb)?),
                    None => Answer::Null,
                }
            }
        })
    }
}
