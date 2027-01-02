// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::file_format::FileFormat;

const MOST_CONTENT_BYTES: usize = 1024 * 1024;
const MOST_ENTRIES: usize = 500;
const MOST_FOLDER_LEVELS: usize = 5;
// azure signs addresses with sig, amazon and google with a parameter that ends in signature
const KEY_ENDINGS: [&str; 6] = ["key", "token", "sig", "signature", "secret", "password"];

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TwinPageContent {
    organisation: String,
    title: String,
    introduction: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start: Option<StartView>,
    catalogue: Vec<CatalogueItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stories: Vec<Story>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartView {
    renderer: Renderer,
    basemap: Basemap,
    camera: Camera,
    entries: Vec<Uuid>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Renderer {
    Cesium,
    Maplibre,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Basemap {
    Liberty,
    Bright,
    Positron,
    Dark,
    Outdoor,
    Osm,
    Satellite,
    Topo,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Camera {
    lng: f64,
    lat: f64,
    height: f64,
    heading: f64,
    pitch: f64,
    roll: f64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Story {
    id: Uuid,
    title: String,
    steps: Vec<StoryStep>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoryStep {
    id: Uuid,
    title: String,
    text: String,
    #[serde(rename = "notes", default, skip_serializing)]
    _speaker_notes: String,
    renderer: Renderer,
    camera: Camera,
    entries: Vec<Uuid>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum CatalogueItem {
    Folder(Folder),
    Entry(Box<Entry>),
}

impl<'de> Deserialize<'de> for CatalogueItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let item = if value.get("children").is_some() {
            serde_json::from_value(value).map(Self::Folder)
        } else {
            serde_json::from_value(value).map(Self::Entry)
        };
        item.map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Folder {
    id: Uuid,
    name: String,
    description: String,
    children: Vec<CatalogueItem>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: Uuid,
    name: String,
    description: String,
    credit: String,
    licence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    click_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    style: Option<Style>,
    source: Source,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Source {
    Dataset(DatasetSource),
    Asset(AssetSource),
    LiveRaster(LiveRasterSource),
    Service(ServiceSource),
    Portal(PortalSource),
    File(FileSource),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DatasetSource {
    dataset_id: Uuid,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetSource {
    asset_id: Uuid,
    form: AssetForm,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AssetForm {
    Tiles3d,
    Imagery,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveRasterSource {
    layer: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ServiceSource {
    Wms(ServiceLayer),
    Wfs(ServiceLayer),
    Wmts(ServiceAddress),
    Xyz(ServiceAddress),
    Pmtiles(ServiceAddress),
    Arcgis(ServiceAddress),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortalSource {
    r#type: PortalType,
    url: String,
    query: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PortalType {
    Ckan,
    Socrata,
    Csw,
    Arcgis,
    MapService,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSource {
    pub file_id: Uuid,
    pub format: FileFormat,
}

type Bounds = [f64; 4];

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceLayer {
    url: String,
    layer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    bounds: Option<Bounds>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceAddress {
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    bounds: Option<Bounds>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tile_zooms: Option<TileZooms>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<WmtsDescription>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WmtsDescription {
    url: String,
    layer: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TileZooms {
    lowest: f64,
    highest: f64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Style {
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    style: Option<FeatureStyle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    symbology: Option<Symbology>,
    #[serde(skip_serializing_if = "Option::is_none")]
    zoom_range: Option<ZoomRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filter: Option<Vec<Condition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    label_field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    click_fields: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voxels: Option<VoxelStyle>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FeatureStyle {
    #[serde(skip_serializing_if = "Option::is_none")]
    radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_width: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    opacity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stroked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    marker_number_field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    marker_title_field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_heights: Option<LineHeights>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "from",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum LineHeights {
    File { added_metres: f64 },
    Height { field: String, added_metres: f64 },
    Depth { field: String },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Symbology {
    Graduated {
        field: String,
        method: BreakMethod,
        ramp: ColorRamp,
        breaks: Vec<f64>,
        colors: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        class_sizes: Option<Vec<SymbolSize>>,
    },
    Categorized {
        field: String,
        categories: Vec<Category>,
    },
    Rules {
        rules: Vec<Rule>,
    },
    Expression {
        expression: String,
        ramp: ColorRamp,
        domain: [f64; 2],
        #[serde(skip_serializing_if = "Option::is_none")]
        sizes: Option<[f64; 2]>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum BreakMethod {
    Equal,
    Quantile,
    ZeroCentred,
    Natural,
    StandardDeviation,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ColorRamp {
    Viridis,
    Magma,
    Inferno,
    Plasma,
    Terrain,
    Rdylgn,
    Spectral,
    Greens,
    Reds,
    Blues,
    Grays,
    Burd,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SymbolSize {
    #[serde(skip_serializing_if = "Option::is_none")]
    radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_width: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Category {
    value: CategoryValue,
    color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_width: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum CategoryValue {
    Text(String),
    Number(f64),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Rule {
    field: String,
    op: Comparison,
    value: String,
    color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_width: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    field: String,
    op: Comparison,
    value: String,
}

#[derive(Debug, Serialize, Deserialize)]
enum Comparison {
    #[serde(rename = "==")]
    Equal,
    #[serde(rename = "!=")]
    NotEqual,
    #[serde(rename = "<")]
    Less,
    #[serde(rename = "<=")]
    LessOrEqual,
    #[serde(rename = ">")]
    Greater,
    #[serde(rename = ">=")]
    GreaterOrEqual,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoomRange {
    min: f64,
    max: f64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VoxelStyle {
    variable: String,
    minimum: f64,
    maximum: f64,
    ramp: ColorRamp,
}

pub fn checked_content(draft: Value, own_host: &str) -> Result<TwinPageContent, String> {
    if draft.to_string().len() > MOST_CONTENT_BYTES {
        return Err("The page is larger than 1 MB.".into());
    }
    if let Some(text) = text_with_key(&draft) {
        let start: String = text.chars().take(80).collect();
        return Err(format!("This text has an access key in it: {start}"));
    }
    let content: TwinPageContent = serde_json::from_value(draft)
        .map_err(|error| format!("The page has a part that cannot be published: {error}"))?;
    if folder_levels(&content.catalogue) > MOST_FOLDER_LEVELS {
        return Err(format!(
            "Folders can be {MOST_FOLDER_LEVELS} levels deep at most."
        ));
    }
    let entries = content.entries();
    if entries.len() > MOST_ENTRIES {
        return Err(format!(
            "The catalogue has more than {MOST_ENTRIES} entries."
        ));
    }
    let mut ids = HashSet::new();
    check_names_and_ids(&content.catalogue, &mut ids)?;
    for entry in &entries {
        entry
            .check(own_host)
            .map_err(|problem| format!("{}: {problem}", entry.name))?;
    }
    let entry_ids: HashSet<Uuid> = entries.iter().map(|entry| entry.id).collect();
    if let Some(start) = &content.start
        && start.entries.iter().any(|id| !entry_ids.contains(id))
    {
        return Err("The start view has an entry that is not in the catalogue.".into());
    }
    let layer_ids: HashSet<Uuid> = entries
        .iter()
        .filter(|entry| entry.is_layer())
        .map(|entry| entry.id)
        .collect();
    check_stories(&content.stories, &layer_ids)?;
    Ok(content)
}

fn check_stories(stories: &[Story], layer_ids: &HashSet<Uuid>) -> Result<(), String> {
    let mut ids = HashSet::new();
    for story in stories {
        if story.title.trim().is_empty() {
            return Err("A story has no title.".into());
        }
        if story.steps.is_empty() {
            return Err(format!("{}: The story has no steps.", story.title));
        }
        if !ids.insert(story.id) || story.steps.iter().any(|step| !ids.insert(step.id)) {
            return Err("Two stories or steps have the same id.".into());
        }
        for step in &story.steps {
            if step.title.trim().is_empty() {
                return Err(format!("{}: A step has no title.", story.title));
            }
            if step.entries.iter().any(|id| !layer_ids.contains(id)) {
                return Err(format!(
                    "{}, {}: The step has an entry that is not a layer of the catalogue.",
                    story.title, step.title
                ));
            }
        }
    }
    Ok(())
}

fn text_with_key(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => has_key_parameter(text).then_some(text),
        Value::Array(values) => values.iter().find_map(text_with_key),
        Value::Object(fields) => fields.values().find_map(text_with_key),
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

fn has_key_parameter(text: &str) -> bool {
    let decoded = percent_encoding::percent_decode_str(text)
        .decode_utf8_lossy()
        .to_lowercase();
    decoded
        .split(['?', '&', ';', '#'])
        .skip(1)
        .filter_map(|parameter| parameter.split_once('='))
        .any(|(name, _)| {
            !name.contains(char::is_whitespace)
                && KEY_ENDINGS.iter().any(|ending| name.ends_with(ending))
        })
}

fn folder_levels(items: &[CatalogueItem]) -> usize {
    items
        .iter()
        .map(|item| match item {
            CatalogueItem::Folder(folder) => 1 + folder_levels(&folder.children),
            CatalogueItem::Entry(_) => 0,
        })
        .max()
        .unwrap_or(0)
}

fn check_names_and_ids(items: &[CatalogueItem], ids: &mut HashSet<Uuid>) -> Result<(), String> {
    for item in items {
        let (id, name) = match item {
            CatalogueItem::Folder(folder) => {
                check_names_and_ids(&folder.children, ids)?;
                (folder.id, &folder.name)
            }
            CatalogueItem::Entry(entry) => (entry.id, &entry.name),
        };
        if name.trim().is_empty() {
            return Err("A name is missing.".into());
        }
        if !ids.insert(id) {
            return Err("Two items of the catalogue have the same id.".into());
        }
    }
    Ok(())
}

fn collect_entries<'a>(items: &'a [CatalogueItem], entries: &mut Vec<&'a Entry>) {
    for item in items {
        match item {
            CatalogueItem::Folder(folder) => collect_entries(&folder.children, entries),
            CatalogueItem::Entry(entry) => entries.push(entry),
        }
    }
}

impl TwinPageContent {
    fn entries(&self) -> Vec<&Entry> {
        let mut entries = Vec::new();
        collect_entries(&self.catalogue, &mut entries);
        entries
    }

    pub fn dataset_ids(&self) -> Vec<Uuid> {
        self.entries()
            .iter()
            .filter_map(|entry| entry.dataset_id())
            .collect()
    }

    pub fn files(&self) -> Vec<(&str, FileSource)> {
        self.entries()
            .into_iter()
            .filter_map(|entry| match entry.source {
                Source::File(source) => Some((entry.name.as_str(), source)),
                _ => None,
            })
            .collect()
    }

    pub fn names_of_closed_datasets(&self, public: &HashSet<Uuid>) -> Vec<&str> {
        self.entries()
            .into_iter()
            .filter(|entry| !entry.is_open(public))
            .map(|entry| entry.name.as_str())
            .collect()
    }

    pub fn without_closed_datasets(mut self, public: &HashSet<Uuid>) -> Self {
        remove_closed_datasets(&mut self.catalogue, public);
        let remaining: HashSet<Uuid> = self.entries().iter().map(|entry| entry.id).collect();
        if let Some(start) = &mut self.start {
            start.entries.retain(|id| remaining.contains(id));
        }
        for step in self.stories.iter_mut().flat_map(|story| &mut story.steps) {
            step.entries.retain(|id| remaining.contains(id));
        }
        self
    }
}

fn remove_closed_datasets(items: &mut Vec<CatalogueItem>, public: &HashSet<Uuid>) {
    items.retain_mut(|item| match item {
        CatalogueItem::Folder(folder) => {
            remove_closed_datasets(&mut folder.children, public);
            true
        }
        CatalogueItem::Entry(entry) => entry.is_open(public),
    });
}

impl Entry {
    fn dataset_id(&self) -> Option<Uuid> {
        match &self.source {
            Source::Dataset(source) => Some(source.dataset_id),
            Source::Asset(_)
            | Source::LiveRaster(_)
            | Source::Service(_)
            | Source::Portal(_)
            | Source::File(_) => None,
        }
    }

    fn is_layer(&self) -> bool {
        !matches!(
            self.source,
            Source::Portal(_)
                | Source::File(FileSource {
                    format: FileFormat::Pdf,
                    ..
                })
        )
    }

    fn is_open(&self, public: &HashSet<Uuid>) -> bool {
        self.dataset_id().is_none_or(|id| public.contains(&id))
    }

    fn check(&self, own_host: &str) -> Result<(), String> {
        let opacity = self
            .style
            .as_ref()
            .and_then(|style| style.style.as_ref())
            .and_then(|style| style.opacity);
        if opacity.is_some_and(|opacity| !(0.0..=1.0).contains(&opacity)) {
            return Err("The opacity is not between 0 and 1.".into());
        }
        match &self.source {
            Source::Dataset(_) | Source::Asset(_) | Source::File(_) => Ok(()),
            Source::LiveRaster(LiveRasterSource { layer }) => check_layer_name(layer),
            Source::Portal(source) => check_service_address(&source.url, own_host),
            Source::Service(ServiceSource::Wms(source) | ServiceSource::Wfs(source)) => {
                check_layer_name(&source.layer)?;
                check_service_address(&source.url, own_host)
            }
            Source::Service(
                ServiceSource::Wmts(source)
                | ServiceSource::Xyz(source)
                | ServiceSource::Pmtiles(source)
                | ServiceSource::Arcgis(source),
            ) => {
                if let Some(TileZooms { lowest, highest }) = source.tile_zooms
                    && [lowest, highest]
                        .iter()
                        .any(|zoom| !(0.0..=30.0).contains(zoom))
                {
                    return Err("A tile zoom is not between 0 and 30.".into());
                }
                if let Some(WmtsDescription { url, layer }) = &source.capabilities {
                    check_layer_name(layer)?;
                    check_service_address(url, own_host)?;
                }
                check_service_address(&source.url, own_host)
            }
        }
    }
}

fn check_layer_name(name: &str) -> Result<(), String> {
    match name.trim().is_empty() {
        true => Err("The name of the layer is missing.".into()),
        false => Ok(()),
    }
}

fn check_service_address(address: &str, own_host: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(address).map_err(|_| "It is not a web address.")?;
    if url.scheme() != "https" {
        return Err("Only services with an https address can be published.".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("The address has a user name or a password in it.".into());
    }
    let own = reqwest::Url::parse(&format!("https://{own_host}"))
        .map_err(|_| "The Host header of the request is not a host name.")?;
    let host_name = |url: &reqwest::Url| {
        url.host_str()
            .map(|host| host.trim_end_matches('.').to_owned())
    };
    if host_name(&url) == host_name(&own) {
        return Err(
            "It is an address of this server. Add the dataset, asset or live layer itself.".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const OWN_HOST: &str = "maps.example.org";
    const DATASET: &str = "0194d3c2-0000-7000-8000-000000000001";
    const ENTRY: &str = "0194d3c2-0000-7000-8000-000000000002";

    fn entry(source: Value) -> Value {
        json!({"id": ENTRY, "name": "Parcels", "description": "", "credit": "", "licence": "", "source": source})
    }

    fn page(catalogue: Value) -> Value {
        json!({"organisation": "City", "title": "Twin", "introduction": "", "catalogue": catalogue})
    }

    fn story(entries: Value) -> Value {
        json!({"id": Uuid::now_v7(), "title": "Harbour", "steps": [{"id": Uuid::now_v7(), "title": "The quay", "text": "**Built** in 1900", "renderer": "cesium",
            "camera": {"lng": 1.0, "lat": 2.0, "height": 3.0, "heading": 0.0, "pitch": -90.0, "roll": 0.0}, "entries": entries}]})
    }

    fn address_problems(address: &str) -> [String; 3] {
        [
            json!({"kind": "service", "type": "xyz", "url": address}),
            json!({"kind": "portal", "type": "ckan", "url": address, "query": ""}),
            json!({"kind": "service", "type": "wmts", "url": "https://a.example.com/{z}/{x}/{y}.png",
                "capabilities": {"url": address, "layer": "ice"}}),
        ]
        .map(|source| checked_content(page(json!([entry(source)])), OWN_HOST).unwrap_err())
    }

    #[test]
    fn a_full_page_is_the_same_after_the_check() {
        let mut styled = entry(json!({"kind": "dataset", "dataset_id": DATASET}));
        styled["click_text"] = json!("**{{name}}** has {{units}} homes");
        styled["style"] = json!({
            "color": "#ff0000",
            "style": {"radius": 4.0, "lineWidth": 1.5, "opacity": 0.5, "filled": true, "stroked": false,
                "markerNumberField": "n", "markerTitleField": "t",
                "lineHeights": {"from": "height", "field": "z", "addedMetres": 2.0}},
            "symbology": {"kind": "categorized", "field": "use", "categories": [
                {"value": "park", "color": "#0f0", "lineWidth": 2.0}, {"value": 3.0, "color": "#00f"}]},
            "zoomRange": {"min": 1.0, "max": 20.0},
            "filter": [{"field": "area", "op": ">=", "value": "5"}],
            "labelField": "name", "clickFields": ["name"],
            "voxels": {"variable": "v", "minimum": 0.0, "maximum": 1.0, "ramp": "rdylgn"},
        });
        let services = [
            json!({"kind": "service", "type": "wms", "url": "https://a.example.com/wms?map=1", "layer": "x", "bounds": [1.0, 2.0, 3.0, 4.0]}),
            json!({"kind": "service", "type": "wmts", "url": "https://a.example.com/{z}/{x}/{y}.png", "tile_zooms": {"lowest": 0.0, "highest": 18.0},
                "capabilities": {"url": "https://a.example.com/wmts", "layer": "ice"}}),
            json!({"kind": "asset", "asset_id": DATASET, "form": "tiles3d"}),
            json!({"kind": "live_raster", "layer": "hillshade"}),
            json!({"kind": "portal", "type": "ckan", "url": "https://data.example.com", "query": "trees"}),
            json!({"kind": "portal", "type": "socrata", "url": "https://data.example.com", "query": ""}),
            json!({"kind": "portal", "type": "csw", "url": "https://a.example.com/csw", "query": ""}),
            json!({"kind": "portal", "type": "arcgis", "url": "https://city.example.com/portal", "query": "owner:city"}),
            json!({"kind": "portal", "type": "map_service", "url": "https://a.example.com/wms?map=1", "query": ""}),
            json!({"kind": "file", "file_id": DATASET, "format": "geojson"}),
            json!({"kind": "file", "file_id": DATASET, "format": "csv"}),
            json!({"kind": "file", "file_id": DATASET, "format": "pdf"}),
        ];
        let others: Vec<Value> = services
            .into_iter()
            .map(|source| {
                let mut other = entry(source);
                other["id"] = json!(Uuid::now_v7());
                other
            })
            .collect();
        let mut draft = page(json!([
            styled,
            {"id": Uuid::now_v7(), "name": "More", "description": "", "children": others},
        ]));
        draft["logo"] = json!(DATASET);
        draft["stories"] = json!([story(json!([ENTRY]))]);
        draft["start"] = json!({"renderer": "maplibre", "basemap": "liberty", "entries": [ENTRY],
            "camera": {"lng": 1.0, "lat": 2.0, "height": 3.0, "heading": 0.0, "pitch": -90.0, "roll": 0.0}});

        let content = checked_content(draft.clone(), OWN_HOST).unwrap();
        assert_eq!(serde_json::to_value(content).unwrap(), draft);
    }

    #[test]
    fn the_start_map_is_a_built_in_basemap() {
        let with_basemap = |basemap: &str| {
            let mut draft = page(json!([]));
            draft["start"] = json!({"renderer": "maplibre", "basemap": basemap, "entries": [],
                "camera": {"lng": 1.0, "lat": 2.0, "height": 3.0, "heading": 0.0, "pitch": -90.0, "roll": 0.0}});
            draft
        };
        for basemap in [
            "liberty",
            "bright",
            "positron",
            "dark",
            "outdoor",
            "osm",
            "satellite",
            "topo",
        ] {
            let draft = with_basemap(basemap);
            let content = checked_content(draft.clone(), OWN_HOST).unwrap();
            assert_eq!(serde_json::to_value(content).unwrap(), draft);
        }
        assert!(checked_content(with_basemap("selfhosted"), OWN_HOST).is_err());
    }

    #[test]
    fn every_symbology_is_kept() {
        for symbology in [
            json!({"kind": "graduated", "field": "a", "method": "zero-centred", "ramp": "burd",
                "breaks": [1.0], "colors": ["#000"], "classSizes": [{"radius": 2.0}]}),
            json!({"kind": "rules", "rules": [{"field": "a", "op": "!=", "value": "1", "color": "#000"}]}),
            json!({"kind": "expression", "expression": "a", "ramp": "viridis", "domain": [0.0, 1.0], "sizes": [1.0, 2.0]}),
        ] {
            let mut styled = entry(json!({"kind": "dataset", "dataset_id": DATASET}));
            styled["style"] = json!({"symbology": symbology});
            let draft = page(json!([styled]));
            let content = checked_content(draft.clone(), OWN_HOST).unwrap();
            assert_eq!(serde_json::to_value(content).unwrap(), draft);
        }
    }

    #[test]
    fn keys_are_refused_wherever_they_are() {
        for address in [
            "https://a.example.com/{z}?key=1",
            "https://a.example.com/{z}?apikey=1",
            "https://a.example.com/{z}?a=1&API_KEY=1",
            "https://a.example.com/{z}?tile_key=1",
            "https://a.example.com/{z}?access_token=1",
            "https://a.example.com/{z}?%74oken=1",
            "https://a.example.com/{z}?map=a;token=1",
            "https://a.example.com/{z}#token=1",
            "https://a.example.com/a.pmtiles?sv=2024&sig=1",
            "https://a.example.com/a.pmtiles?X-Amz-Signature=1",
            "https://a.example.com/{z}?client_secret=1",
            "https://a.example.com/{z}?password=1",
        ] {
            for problem in address_problems(address) {
                assert!(problem.contains("access key"), "{address}: {problem}");
            }
        }
        let mut draft = page(json!([entry(json!({"kind": "live_raster", "layer": "x"}))]));
        draft["catalogue"][0]["description"] = json!("see https://a.example.com/?tile_key=1");
        assert!(checked_content(draft, OWN_HOST).is_err());
        let portal = json!({"kind": "portal", "type": "ckan", "url": "https://a.example.com", "query": "?apikey=1"});
        assert!(checked_content(page(json!([entry(portal)])), OWN_HOST).is_err());
        assert!(!has_key_parameter(
            "Is it open? Yes, the token = free & keyless=1"
        ));
    }

    #[test]
    fn service_and_portal_addresses_are_checked() {
        for (address, problem) in [
            ("http://a.example.com/{z}", "https"),
            ("https://me:secret@a.example.com/{z}", "user name"),
            ("https://MAPS.example.org/api/v1/datasets", "this server"),
            ("https://maps.example.org.:8443/{z}", "this server"),
            ("/api/v1/datasets", "web address"),
        ] {
            for found in address_problems(address) {
                assert!(found.contains(problem), "{address}: {found}");
            }
        }
    }

    #[test]
    fn unknown_fields_are_refused_at_every_level() {
        let sources = [
            json!({"kind": "dataset", "dataset_id": DATASET, "url": "x"}),
            json!({"kind": "service", "type": "wms", "url": "https://a.example.com", "layer": "a", "tile_key": "x"}),
            json!({"kind": "file", "file_id": DATASET}),
            json!({"kind": "file", "file_id": DATASET, "format": "html"}),
            json!({"kind": "file", "file_id": DATASET, "format": "pdf", "url": "https://a.example.com"}),
            json!({"kind": "portal", "type": "opendatasoft", "url": "https://a.example.com", "query": ""}),
            json!({"kind": "portal", "type": "ckan", "url": "https://a.example.com", "query": "", "token": "x"}),
        ];
        for source in sources {
            assert!(checked_content(page(json!([entry(source)])), OWN_HOST).is_err());
        }
        let mut draft = page(json!([]));
        draft["notes"] = json!("speaker notes");
        assert!(checked_content(draft, OWN_HOST).is_err());
    }

    #[test]
    fn limits_are_checked() {
        let mut nested = json!([]);
        for _ in 0..=MOST_FOLDER_LEVELS {
            nested =
                json!([{"id": Uuid::now_v7(), "name": "f", "description": "", "children": nested}]);
        }
        assert!(
            checked_content(page(nested), OWN_HOST)
                .unwrap_err()
                .contains("levels")
        );

        let live = json!({"kind": "live_raster", "layer": "x"});
        let twice = page(json!([entry(live.clone()), entry(live.clone())]));
        assert!(
            checked_content(twice, OWN_HOST)
                .unwrap_err()
                .contains("same id")
        );

        let many: Vec<Value> = (0..=MOST_ENTRIES)
            .map(|_| {
                let mut other = entry(live.clone());
                other["id"] = json!(Uuid::now_v7());
                other
            })
            .collect();
        assert!(
            checked_content(page(json!(many)), OWN_HOST)
                .unwrap_err()
                .contains("500")
        );

        let mut large = page(json!([]));
        large["introduction"] = json!("a".repeat(MOST_CONTENT_BYTES));
        assert!(
            checked_content(large, OWN_HOST)
                .unwrap_err()
                .contains("1 MB")
        );
    }

    #[test]
    fn speaker_notes_are_not_published() {
        let mut draft = page(json!([]));
        draft["stories"] = json!([story(json!([]))]);
        let without_notes = draft.clone();
        draft["stories"][0]["steps"][0]["notes"] = json!("Pause here");
        let content = checked_content(draft, OWN_HOST).unwrap();
        assert_eq!(serde_json::to_value(content).unwrap(), without_notes);
    }

    #[test]
    fn stories_are_checked() {
        let portal =
            json!({"kind": "portal", "type": "ckan", "url": "https://a.example.com", "query": ""});
        let file = |format: &str| json!({"kind": "file", "file_id": DATASET, "format": format});
        type Change = fn(&mut Value);
        let problem = |source: Value, change: Change| {
            let mut draft = page(json!([entry(source)]));
            draft["stories"] = json!([story(json!([ENTRY]))]);
            change(&mut draft["stories"]);
            checked_content(draft, OWN_HOST).err()
        };
        assert_eq!(problem(file("csv"), |_| ()), None);
        for source in [portal, file("pdf")] {
            let found = problem(source, |_| ()).unwrap();
            assert!(found.contains("not a layer of the catalogue"), "{found}");
        }

        let changes: [(Change, &str); 9] = [
            (
                |stories| stories[0]["steps"][0]["entries"] = json!([ENTRY, Uuid::now_v7()]),
                "Harbour, The quay: The step has an entry that is not a layer",
            ),
            (
                |stories| stories[0]["title"] = json!(" "),
                "story has no title",
            ),
            (
                |stories| stories[0]["steps"][0]["title"] = json!(""),
                "step has no title",
            ),
            (|stories| stories[0]["steps"] = json!([]), "has no steps"),
            (
                |stories| stories[0]["steps"][0]["id"] = stories[0]["id"].clone(),
                "same id",
            ),
            (|stories| stories[0]["notes"] = json!("a"), "`notes`"),
            (
                |stories| stories[0]["steps"][0]["speaker_notes"] = json!("a"),
                "`speaker_notes`",
            ),
            (
                |stories| stories[0]["steps"][0]["camera"]["zoom"] = json!(1),
                "`zoom`",
            ),
            (
                |stories| stories[0]["steps"][0]["text"] = json!("https://a.example.com/?token=1"),
                "access key",
            ),
        ];
        for (change, expected) in changes {
            let found = problem(file("csv"), change).unwrap();
            assert!(found.contains(expected), "{expected}: {found}");
        }
    }

    #[test]
    fn closed_datasets_leave_the_catalogue_the_start_view_and_the_stories() {
        let mut draft = page(json!([
            {"id": Uuid::now_v7(), "name": "Plans", "description": "", "children": [entry(json!({"kind": "dataset", "dataset_id": DATASET}))]},
        ]));
        draft["start"] = json!({"renderer": "maplibre", "basemap": "liberty", "entries": [ENTRY],
            "camera": {"lng": 1, "lat": 2, "height": 3, "heading": 0, "pitch": -90, "roll": 0}});
        draft["stories"] = json!([story(json!([ENTRY]))]);
        let content = checked_content(draft, OWN_HOST).unwrap();
        assert_eq!(
            content.names_of_closed_datasets(&HashSet::new()),
            ["Parcels"]
        );

        let left = serde_json::to_value(content.without_closed_datasets(&HashSet::new())).unwrap();
        assert_eq!(left["catalogue"][0]["children"], json!([]));
        assert_eq!(left["start"]["entries"], json!([]));
        assert_eq!(left["stories"][0]["steps"][0]["entries"], json!([]));
        assert!(!left.to_string().contains(ENTRY));
        assert!(!left.to_string().contains("Parcels"));
    }
}
