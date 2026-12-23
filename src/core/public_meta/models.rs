use serde::Deserialize;

use crate::db::PersonEntry;

pub(super) struct WikidataInfo {
    pub(super) zh_title: Option<String>,
    pub(super) en_title: Option<String>,
    pub(super) zh_desc: Option<String>,
    pub(super) en_desc: Option<String>,
    pub(super) zhwiki_title: Option<String>,
    pub(super) enwiki_title: Option<String>,
    pub(super) premiere_date: Option<String>,
    pub(super) runtime_minutes: Option<i64>,
    pub(super) genres: Vec<String>,
    pub(super) studios: Vec<String>,
    pub(super) people: Vec<PersonEntry>,
}

#[derive(Deserialize)]
pub(super) struct ImdbSuggestResponse {
    #[serde(default)]
    pub(super) d: Vec<ImdbSuggestItem>,
}

#[derive(Deserialize)]
pub(super) struct ImdbSuggestItem {
    pub(super) id: String,
    #[serde(default)]
    pub(super) l: String,
    pub(super) q: Option<String>,
    pub(super) qid: Option<String>,
    pub(super) y: Option<i32>,
    pub(super) s: Option<String>,
    pub(super) i: Option<ImdbSuggestImg>,
}

#[derive(Deserialize)]
pub(super) struct ImdbSuggestImg {
    #[serde(rename = "imageUrl")]
    pub(super) image_url: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct WikidataSearchResp {
    pub(super) query: Option<WikidataSearchQuery>,
}

#[derive(Deserialize)]
pub(super) struct WikidataSearchQuery {
    #[serde(default)]
    pub(super) search: Vec<WikidataSearchHit>,
}

#[derive(Deserialize)]
pub(super) struct WikidataSearchHit {
    pub(super) title: String,
}

#[derive(Deserialize)]
pub(super) struct WikiSummaryResp {
    pub(super) extract: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvMazeSearchRow {
    pub(super) show: TvMazeShow,
}

#[derive(Deserialize)]
pub(super) struct TvMazeShow {
    pub(super) id: i64,
    pub(super) name: String,
    #[serde(default)]
    pub(super) genres: Vec<String>,
    pub(super) runtime: Option<i64>,
    #[serde(rename = "averageRuntime")]
    pub(super) average_runtime: Option<i64>,
    pub(super) premiered: Option<String>,
    pub(super) rating: Option<TvMazeRating>,
    pub(super) network: Option<TvMazeNetwork>,
    #[serde(rename = "webChannel")]
    pub(super) web_channel: Option<TvMazeNetwork>,
    pub(super) externals: Option<TvMazeExternals>,
    pub(super) image: Option<TvMazeImage>,
    pub(super) summary: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvMazeRating {
    pub(super) average: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct TvMazeNetwork {
    pub(super) name: String,
}

#[derive(Deserialize)]
pub(super) struct TvMazeExternals {
    pub(super) imdb: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvMazeImage {
    pub(super) medium: Option<String>,
    pub(super) original: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvMazeCastRow {
    pub(super) person: TvMazeNamed,
    pub(super) character: Option<TvMazeNamed>,
}

#[derive(Deserialize)]
pub(super) struct TvMazeCrewRow {
    #[serde(rename = "type")]
    pub(super) crew_type: String,
    pub(super) person: TvMazeNamed,
}

#[derive(Deserialize)]
pub(super) struct TvMazeNamed {
    pub(super) name: String,
    #[serde(default)]
    pub(super) image: Option<TvMazeImage>,
}

#[derive(Deserialize)]
pub(super) struct TvMazeSeason {
    pub(super) number: i32,
    pub(super) name: Option<String>,
    pub(super) summary: Option<String>,
    pub(super) image: Option<TvMazeImage>,
}

#[derive(Deserialize)]
pub(super) struct TvMazeEpisode {
    pub(super) season: i32,
    pub(super) number: Option<i32>,
    pub(super) name: Option<String>,
    pub(super) airdate: Option<String>,
    pub(super) runtime: Option<i64>,
    pub(super) rating: Option<TvMazeRating>,
    pub(super) summary: Option<String>,
    pub(super) image: Option<TvMazeImage>,
}
