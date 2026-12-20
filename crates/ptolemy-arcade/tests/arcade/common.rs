// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_arcade::value::{lock, to_text};
use ptolemy_arcade::{Answer, ArcadeError, GeometryQuery, Globals, Host, Value, evaluate, parse};
use time::macros::datetime;

pub struct NoDatabase;

impl Host for NoDatabase {
    async fn run_geometry_query(&mut self, query: GeometryQuery) -> Result<Answer, String> {
        Err(format!("no database for {}", query.select))
    }
}

pub fn globals() -> Globals {
    Globals::new(datetime!(2026-12-20 10:30:00 UTC))
}

pub async fn evaluate_with(source: &str, globals: &Globals) -> Result<Value, ArcadeError> {
    let program = parse(source).unwrap_or_else(|e| panic!("{source}: {e}"));
    evaluate(&program, globals, &mut NoDatabase).await
}

pub async fn run(source: &str) -> Value {
    evaluate_with(source, &globals())
        .await
        .unwrap_or_else(|e| panic!("{source}: {e}"))
}

pub async fn fails(source: &str) -> String {
    match evaluate_with(source, &globals()).await {
        Ok(value) => panic!("{source} gave {value:?}, not an error"),
        Err(e) => e.to_string(),
    }
}

pub fn shown(value: &Value) -> String {
    match value {
        Value::Text(text) => format!("{text:?}"),
        Value::Array(items) => {
            let items: Vec<String> = lock(items).iter().map(shown).collect();
            format!("[{}]", items.join(","))
        }
        Value::Dictionary(dictionary) => {
            let entries: Vec<String> = lock(dictionary)
                .entries()
                .iter()
                .map(|(k, v)| format!("{k:?}:{}", shown(v)))
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        other => to_text(other).unwrap_or_else(|e| e.to_string()),
    }
}

pub async fn gives(source: &str) -> String {
    shown(&run(source).await)
}
