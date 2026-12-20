// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_arcade::value::lock;
use ptolemy_arcade::{Answer, GeometryQuery, Globals, Host, Value, evaluate, parse};
use serde_json::{Value as Json, json};
use time::OffsetDateTime;

struct NoDatabase;

impl Host for NoDatabase {
    async fn run_geometry_query(&mut self, query: GeometryQuery) -> Result<Answer, String> {
        Err(format!("no database for {}", query.select))
    }
}

fn canonical(value: &Value) -> Json {
    match value {
        Value::Number(n) if n.is_nan() => Json::String("NaN".into()),
        Value::Number(n) if n.is_infinite() => {
            Json::String(if *n > 0.0 { "Infinity" } else { "-Infinity" }.into())
        }
        Value::Array(items) => Json::Array(lock(items).iter().map(canonical).collect()),
        Value::Dictionary(dictionary) => Json::Object(
            lock(dictionary)
                .entries()
                .iter()
                .map(|(key, value)| (key.clone(), canonical(value)))
                .collect(),
        ),
        other => other
            .to_json()
            .unwrap_or_else(|_| Json::String(other.type_name().to_string())),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let [_, corpus_path, output_path] = arguments.as_slice() else {
        panic!("usage: parity <corpus.txt> <output.json>");
    };
    let corpus = std::fs::read_to_string(corpus_path).expect("the corpus is readable");
    let globals = Globals::new(OffsetDateTime::now_utc());
    let mut results = Vec::new();
    for expression in corpus.replace("\r\n", "\n").split("\n---\n") {
        let outcome = match parse(expression) {
            Ok(program) => evaluate(&program, &globals, &mut NoDatabase).await,
            Err(e) => {
                results.push(json!({"error": e.to_string()}));
                continue;
            }
        };
        results.push(match outcome {
            Ok(value) => json!({"value": canonical(&value)}),
            Err(e) => json!({"error": e.to_string()}),
        });
    }
    std::fs::write(output_path, Json::Array(results).to_string()).expect("the output is writable");
}
