use std::collections::{HashMap, HashSet};

use futures_util::stream::{self, StreamExt};
use serde_json::Value;

use crate::db::PersonEntry;

use super::models::*;
use super::wiki_parser::WikiPersonEntry;
use super::{
    extract_bangumi_image, imdb_thumb_url, is_unrelated_wiki_description,
    pick_exact_bangumi_subject_id, PublicMetadataClient,
};

impl PublicMetadataClient {
    pub(super) async fn imdb_suggest(&self, term: &str) -> Result<Vec<ImdbSuggestItem>, String> {
        let encoded = urlencoding::encode(term.trim());
        let url = format!("{}/suggestion/x/{encoded}.json", self.imdb_suggest_base);
        let resp: ImdbSuggestResponse = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("公开片源搜索失败: {e}"))?
            .error_for_status()
            .map_err(|e| format!("公开片源 HTTP 错误: {e}"))?
            .json()
            .await
            .map_err(|e| format!("公开片源 JSON 解析失败: {e}"))?;
        Ok(resp.d)
    }

    pub(super) async fn fetch_wikidata_by_imdb(&self, imdb_id: &str) -> Option<WikidataInfo> {
        let api = format!("{}/w/api.php", self.wikidata_base);
        let sr = format!("haswbstatement:P345={imdb_id}");
        let search_resp = self
            .http
            .get(&api)
            .query(&[
                ("action", "query"),
                ("list", "search"),
                ("srsearch", sr.as_str()),
                ("format", "json"),
            ])
            .send()
            .await
            .ok()?;
        let search_json: WikidataSearchResp = search_resp.json().await.ok()?;
        let qid = search_json.query?.search.first()?.title.clone();

        let ent_resp = self
            .http
            .get(&api)
            .query(&[
                ("action", "wbgetentities"),
                ("ids", qid.as_str()),
                ("props", "labels|descriptions|sitelinks|claims"),
                ("languages", "zh-cn|zh-hans|zh|en"),
                ("sitefilter", "zhwiki|enwiki"),
                ("format", "json"),
            ])
            .send()
            .await
            .ok()?;
        let ent_json: Value = ent_resp.json().await.ok()?;
        let ent = ent_json.get("entities")?.get(&qid)?;

        let pick_label_from = |obj: &Value, langs: &[&str]| -> Option<String> {
            let labels = obj.get("labels")?;
            langs.iter().find_map(|l| {
                labels
                    .get(*l)
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
        };
        let pick_desc_from = |obj: &Value, langs: &[&str]| -> Option<String> {
            let descs = obj.get("descriptions")?;
            langs.iter().find_map(|l| {
                descs
                    .get(*l)
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
        };
        let zhwiki_title = ent
            .pointer("/sitelinks/zhwiki/title")
            .and_then(Value::as_str)
            .map(str::to_string);
        let enwiki_title = ent
            .pointer("/sitelinks/enwiki/title")
            .and_then(Value::as_str)
            .map(str::to_string);

        // 提取 Wikidata claims 中的演职员、类型、制片商、片长、首映日
        let mut people_refs: Vec<(&'static str, String, Option<String>)> = Vec::new();
        let mut genre_qids: Vec<String> = Vec::new();
        let mut studio_qids: Vec<String> = Vec::new();
        let mut runtime_minutes: Option<i64> = None;
        let mut premiere_date: Option<String> = None;

        if let Some(claims) = ent.get("claims") {
            let collect_people = |prop: &str, ptype: &'static str, limit: usize, out: &mut Vec<(&'static str, String, Option<String>)>| {
                if let Some(arr) = claims.get(prop).and_then(Value::as_array) {
                    let mut count = 0usize;
                    for stmt in arr {
                        if count >= limit {
                            break;
                        }
                        let Some(pid) = stmt.pointer("/mainsnak/datavalue/value/id").and_then(Value::as_str) else {
                            continue;
                        };
                        let role_qid = stmt
                            .pointer("/qualifiers/P453/0/datavalue/value/id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        out.push((ptype, pid.to_string(), role_qid));
                        count += 1;
                    }
                }
            };

            collect_people("P57", "Director", 5, &mut people_refs);
            collect_people("P58", "Writer", 5, &mut people_refs);
            // 演员 P161 与配音 P725 合计上限 30
            let before_cast = people_refs.len();
            collect_people("P161", "Actor", 30, &mut people_refs);
            let remaining = 30usize.saturating_sub(people_refs.len() - before_cast);
            if remaining > 0 {
                collect_people("P725", "Actor", remaining, &mut people_refs);
            }
            collect_people("P162", "Producer", 3, &mut people_refs);

            if let Some(arr) = claims.get("P136").and_then(Value::as_array) {
                for stmt in arr.iter().take(6) {
                    if let Some(id) = stmt.pointer("/mainsnak/datavalue/value/id").and_then(Value::as_str) {
                        genre_qids.push(id.to_string());
                    }
                }
            }
            if let Some(arr) = claims.get("P272").and_then(Value::as_array) {
                for stmt in arr.iter().take(4) {
                    if let Some(id) = stmt.pointer("/mainsnak/datavalue/value/id").and_then(Value::as_str) {
                        studio_qids.push(id.to_string());
                    }
                }
            }
            if let Some(arr) = claims.get("P2047").and_then(Value::as_array) {
                for stmt in arr {
                    let Some(val) = stmt.pointer("/mainsnak/datavalue/value") else { continue };
                    let Some(amount_s) = val.get("amount").and_then(Value::as_str) else { continue };
                    let Ok(num) = amount_s.trim().trim_start_matches('+').parse::<f64>() else { continue };
                    if num <= 0.0 { continue; }
                    let unit = val.get("unit").and_then(Value::as_str).unwrap_or("");
                    if unit.ends_with("/Q7727") || unit == "Q7727" {
                        runtime_minutes = Some(num.round() as i64);
                        break;
                    } else if unit.ends_with("/Q11574") || unit == "Q11574" {
                        runtime_minutes = Some((num / 60.0).round() as i64);
                        break;
                    } else if num <= 600.0 {
                        runtime_minutes = Some(num.round() as i64);
                        break;
                    }
                }
            }
            if let Some(arr) = claims.get("P577").and_then(Value::as_array) {
                let mut dates: Vec<String> = Vec::new();
                for stmt in arr {
                    if let Some(t) = stmt.pointer("/mainsnak/datavalue/value/time").and_then(Value::as_str) {
                        // 形如 "+2019-07-26T00:00:00Z"
                        let cleaned = t.trim_start_matches('+');
                        if cleaned.len() >= 10 {
                            let d = &cleaned[..10];
                            if !d.ends_with("-00-00") && !d.ends_with("-00") {
                                dates.push(d.to_string());
                            }
                        }
                    }
                }
                dates.sort();
                premiere_date = dates.into_iter().next();
            }
        }

        // 汇总所有待解析 QID（人物、角色、类型、制片商），分批 <= 50 调 wbgetentities
        let mut all_qids: Vec<String> = Vec::new();
        let mut seen_qids: HashSet<String> = HashSet::new();
        let mut push_qid = |id: &str| {
            if seen_qids.insert(id.to_string()) {
                all_qids.push(id.to_string());
            }
        };
        for (_, pid, rq) in &people_refs {
            push_qid(pid);
            if let Some(ref r) = rq {
                push_qid(r);
            }
        }
        for g in &genre_qids {
            push_qid(g);
        }
        for s in &studio_qids {
            push_qid(s);
        }

        let resolved = self.fetch_wikidata_entities_map(&all_qids).await;
        let preferred_langs: &[&str] = if self.wants_zh() {
            &["zh-cn", "zh-hans", "zh", "en"]
        } else {
            &["en", "zh-cn", "zh-hans", "zh"]
        };

        let mut people: Vec<PersonEntry> = Vec::new();
        let mut seen_people: HashSet<(String, String)> = HashSet::new();
        for (ptype, pid, rq) in people_refs {
            let Some((name, img_file)) = resolved.get(&pid) else {
                continue;
            };
            if name.trim().is_empty() {
                continue;
            }
            if !seen_people.insert((ptype.to_string(), name.to_lowercase())) {
                continue;
            }
            let role = rq
                .as_deref()
                .and_then(|r| resolved.get(r))
                .map(|(rn, _)| rn.clone())
                .filter(|s| !s.trim().is_empty());
            let thumb = img_file.as_deref().map(|f| {
                format!(
                    "{}/wiki/Special:FilePath/{}?width=300",
                    self.commons_base,
                    urlencoding::encode(f)
                )
            });
            people.push(PersonEntry {
                name: name.clone(),
                role,
                person_type: ptype.to_string(),
                thumb,
            });
        }
        // 确保按首选语言解析（resolved 已按 preferred_langs 选好）
        let _ = preferred_langs;

        let genres: Vec<String> = genre_qids
            .into_iter()
            .filter_map(|g| resolved.get(&g).map(|(n, _)| n.clone()))
            .filter(|s| !s.trim().is_empty())
            .collect();
        let studios: Vec<String> = studio_qids
            .into_iter()
            .filter_map(|s| resolved.get(&s).map(|(n, _)| n.clone()))
            .filter(|s| !s.trim().is_empty())
            .collect();

        Some(WikidataInfo {
            zh_title: pick_label_from(ent, &["zh-cn", "zh-hans", "zh"]),
            en_title: pick_label_from(ent, &["en"]),
            zh_desc: pick_desc_from(ent, &["zh-cn", "zh-hans", "zh"]),
            en_desc: pick_desc_from(ent, &["en"]),
            zhwiki_title,
            enwiki_title,
            premiere_date,
            runtime_minutes,
            genres,
            studios,
            people,
        })
    }

    pub(super) async fn fetch_wikidata_entities_map(
        &self,
        qids: &[String],
    ) -> HashMap<String, (String, Option<String>)> {
        let mut out: HashMap<String, (String, Option<String>)> = HashMap::new();
        if qids.is_empty() {
            return out;
        }
        let api = format!("{}/w/api.php", self.wikidata_base);
        let langs: &[&str] = if self.wants_zh() {
            &["zh-cn", "zh-hans", "zh", "en"]
        } else {
            &["en", "zh-cn", "zh-hans", "zh"]
        };

        for chunk in qids.chunks(50) {
            let joined = chunk.join("|");
            let Ok(resp) = self
                .http
                .get(&api)
                .query(&[
                    ("action", "wbgetentities"),
                    ("ids", joined.as_str()),
                    ("props", "labels|claims"),
                    ("languages", "zh-cn|zh-hans|zh|en"),
                    ("format", "json"),
                ])
                .send()
                .await
            else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(json) = resp.json::<Value>().await else {
                continue;
            };
            let Some(entities) = json.get("entities").and_then(Value::as_object) else {
                continue;
            };
            for (id, obj) in entities {
                let name = obj.get("labels").and_then(|labels| {
                    langs.iter().find_map(|l| {
                        labels
                            .get(*l)
                            .and_then(|v| v.get("value"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                });
                let Some(name) = name else { continue };
                let p18_file = obj
                    .pointer("/claims/P18/0/mainsnak/datavalue/value")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                out.insert(id.clone(), (name, p18_file));
            }
        }
        out
    }

    pub(super) async fn fetch_wiki_wikitext(&self, wiki_base: &str, page_title: &str) -> Option<String> {
        let api = format!("{wiki_base}/w/api.php");
        let resp = self
            .http
            .get(&api)
            .query(&[
                ("action", "query"),
                ("prop", "revisions"),
                ("rvprop", "content"),
                ("rvslots", "main"),
                ("redirects", "1"),
                ("titles", page_title),
                ("format", "json"),
            ])
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let json: Value = resp.json().await.ok()?;
        let pages = json.pointer("/query/pages")?.as_object()?;
        for page in pages.values() {
            if let Some(content) = page
                .pointer("/revisions/0/slots/main/*")
                .or_else(|| page.pointer("/revisions/0/slots/main/content"))
                .or_else(|| page.pointer("/revisions/0/*"))
                .and_then(Value::as_str)
            {
                if !content.trim().is_empty() {
                    return Some(content.to_string());
                }
            }
        }
        None
    }

    pub(super) async fn fill_wiki_pageimages(&self, wiki_base: &str, entries: &mut [WikiPersonEntry]) {
        let mut title_to_indices: HashMap<String, Vec<usize>> = HashMap::new();
        let mut titles: Vec<String> = Vec::new();

        // 仅查询显式带有维基词条链接的人物，严禁用无链接裸姓名匹配无关同名页面
        for (idx, item) in entries.iter().enumerate().take(30) {
            if item.person.thumb.is_some() {
                continue;
            }
            let Some(raw_title) = item.wiki_title.as_deref() else {
                continue;
            };
            let title = raw_title.trim();
            if title.is_empty() {
                continue;
            }
            let e = title_to_indices.entry(title.to_string()).or_default();
            if e.is_empty() {
                titles.push(title.to_string());
            }
            e.push(idx);
        }
        if titles.is_empty() {
            return;
        }

        let api = format!("{wiki_base}/w/api.php");
        for chunk in titles.chunks(50) {
            let joined = chunk.join("|");
            let Ok(resp) = self
                .http
                .get(&api)
                .query(&[
                    ("action", "query"),
                    ("prop", "pageimages|description"),
                    ("pithumbsize", "300"),
                    ("redirects", "1"),
                    ("titles", joined.as_str()),
                    ("format", "json"),
                ])
                .send()
                .await
            else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(json) = resp.json::<Value>().await else {
                continue;
            };

            // 构建 from -> to 规范化与重定向映射，支持多跳回溯
            let mut alias_map: HashMap<String, String> = HashMap::new();
            for arr_path in ["/query/normalized", "/query/redirects"] {
                if let Some(arr) = json.pointer(arr_path).and_then(Value::as_array) {
                    for pair in arr {
                        if let (Some(f), Some(t)) = (
                            pair.get("from").and_then(Value::as_str),
                            pair.get("to").and_then(Value::as_str),
                        ) {
                            alias_map.insert(f.to_string(), t.to_string());
                        }
                    }
                }
            }

            let mut page_thumbs: HashMap<String, String> = HashMap::new();
            if let Some(pages) = json.pointer("/query/pages").and_then(Value::as_object) {
                for page in pages.values() {
                    let Some(t) = page.get("title").and_then(Value::as_str) else {
                        continue;
                    };
                    if let Some(desc) = page.get("description").and_then(Value::as_str) {
                        if is_unrelated_wiki_description(desc) {
                            continue;
                        }
                    }
                    if let Some(src) = page.pointer("/thumbnail/source").and_then(Value::as_str) {
                        if !src.trim().is_empty() {
                            page_thumbs.insert(t.to_string(), src.to_string());
                        }
                    }
                }
            }

            for orig_title in chunk {
                let mut cur = orig_title.clone();
                for _ in 0..4 {
                    if let Some(next) = alias_map.get(&cur) {
                        cur = next.clone();
                    } else {
                        break;
                    }
                }
                let thumb = page_thumbs
                    .get(&cur)
                    .or_else(|| page_thumbs.get(orig_title));
                if let Some(url) = thumb {
                    if let Some(idxs) = title_to_indices.get(orig_title) {
                        for &i in idxs {
                            if entries[i].person.thumb.is_none() {
                                entries[i].person.thumb = Some(url.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    pub(super) async fn fetch_wiki_summary(&self, wiki_base: &str, page_title: &str) -> Option<String> {
        let normalized = page_title.replace(' ', "_");
        let encoded = urlencoding::encode(&normalized);
        let url = format!("{wiki_base}/api/rest_v1/page/summary/{encoded}");
        let resp = self.http.get(&url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let s: WikiSummaryResp = resp.json().await.ok()?;
        s.extract.filter(|t| !t.trim().is_empty())
    }

    // ---------- Bangumi 官方开放 API（免 Key，补全动画/华语演职员高清头像） ----------

    pub(super) async fn fetch_bangumi_enrichment(
        &self,
        title: &str,
        original_title: Option<&str>,
        year: Option<i32>,
    ) -> (Option<String>, Vec<PersonEntry>) {
        let base = self.bangumi_base.trim();
        if base.is_empty() || title.trim().is_empty() {
            return (None, Vec::new());
        }
        let search_url = format!("{base}/v0/search/subjects?limit=8");
        let payload = serde_json::json!({
            "keyword": title.trim(),
            "filter": { "type": [2, 6] }
        });
        let Ok(resp) = self
            .http
            .post(&search_url)
            .header("Accept", "application/json")
            .json(&payload)
            .send()
            .await
        else {
            return (None, Vec::new());
        };
        if !resp.status().is_success() {
            return (None, Vec::new());
        }
        let Ok(search_json) = resp.json::<Value>().await else {
            return (None, Vec::new());
        };
        let Some(data) = search_json.get("data").and_then(Value::as_array) else {
            return (None, Vec::new());
        };
        let Some(subject_id) = pick_exact_bangumi_subject_id(data, title, original_title, year)
        else {
            return (None, Vec::new());
        };
        let zh_title = data
            .iter()
            .find(|item| item.get("id").and_then(Value::as_i64) == Some(subject_id))
            .and_then(|item| item.get("name_cn").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().any(super::is_cjk))
            .map(str::to_string);

        let mut out: Vec<PersonEntry> = Vec::new();
        let chars_url = format!("{base}/v0/subjects/{subject_id}/characters");
        let persons_url = format!("{base}/v0/subjects/{subject_id}/persons");
        let (chars_res, persons_res) = tokio::join!(
            self.http
                .get(&chars_url)
                .header("Accept", "application/json")
                .send(),
            self.http
                .get(&persons_url)
                .header("Accept", "application/json")
                .send()
        );

        if let Ok(r) = chars_res {
            if r.status().is_success() {
                if let Ok(arr) = r.json::<Vec<Value>>().await {
                    for ch in arr {
                        let role = ch
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let Some(actors) = ch.get("actors").and_then(Value::as_array) else {
                            continue;
                        };
                        for a in actors {
                            let Some(name) = a
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            else {
                                continue;
                            };
                            let thumb = extract_bangumi_image(a.get("images"));
                            out.push(PersonEntry {
                                name: name.to_string(),
                                role: role.clone(),
                                person_type: "Actor".to_string(),
                                thumb,
                            });
                        }
                    }
                }
            }
        }

        if let Ok(r) = persons_res {
            if r.status().is_success() {
                if let Ok(arr) = r.json::<Vec<Value>>().await {
                    for p in arr {
                        let rel = p.get("relation").and_then(Value::as_str).unwrap_or("");
                        let ptype = match rel {
                            "导演" | "监督" | "監督" => "Director",
                            "脚本" | "编剧" | "編劇" => "Writer",
                            "监制" | "監製" | "制片人" | "製片人" => "Producer",
                            "主演" | "配角" => "Actor",
                            _ => continue,
                        };
                        let Some(name) = p
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let thumb = extract_bangumi_image(p.get("images"));
                        out.push(PersonEntry {
                            name: name.to_string(),
                            role: if ptype == "Actor" {
                                None
                            } else {
                                Some(ptype.to_string())
                            },
                            person_type: ptype.to_string(),
                            thumb,
                        });
                    }
                }
            }
        }

        (zh_title, out)
    }

    // ---------- IMDb Suggest 国际演员精准头像兜底 ----------

    pub(super) async fn fill_imdb_person_thumbs(&self, people: &mut [PersonEntry], movie_hints: &[&str]) {
        let targets: Vec<(usize, String)> = people
            .iter()
            .enumerate()
            .take(10)
            .filter_map(|(i, p)| {
                if p.thumb.is_some() {
                    return None;
                }
                let name = p.name.trim();
                // 仅针对含 ASCII 字母的国际姓名做兜底查询，避免纯中文姓名无谓请求
                if name.is_empty() || !name.chars().any(|c| c.is_ascii_alphabetic()) {
                    return None;
                }
                Some((i, name.to_string()))
            })
            .collect();

        if targets.is_empty() {
            return;
        }

        let hints_lower: Vec<String> = movie_hints
            .iter()
            .map(|h| h.trim().to_lowercase())
            .filter(|h| h.len() >= 2)
            .collect();

        let results: Vec<(usize, Option<String>)> =
            stream::iter(targets.into_iter().map(|(idx, name)| {
                let hints_ref = &hints_lower;
                async move {
                    let Ok(items) = self.imdb_suggest(&name).await else {
                        return (idx, None);
                    };
                    let found = items.into_iter().find_map(|it| {
                        if !it.id.starts_with("nm") {
                            return None;
                        }
                        if !it.l.trim().eq_ignore_ascii_case(name.trim()) {
                            return None;
                        }
                        let summary_l = it.s.as_deref().unwrap_or("").to_ascii_lowercase();
                        let role_ok = ["actor", "actress", "director", "writer", "producer"]
                            .iter()
                            .any(|k| summary_l.contains(k));
                        let title_ok = hints_ref.iter().any(|h| summary_l.contains(h));
                        if !role_ok && !title_ok {
                            return None;
                        }
                        let url = it.i?.image_url?;
                        let trimmed = url.trim();
                        if trimmed.is_empty() {
                            None
                        } else {
                            Some(imdb_thumb_url(trimmed))
                        }
                    });
                    (idx, found)
                }
            }))
            .buffer_unordered(4)
            .collect()
            .await;

        for (idx, thumb) in results {
            if let Some(u) = thumb {
                if people[idx].thumb.is_none() {
                    people[idx].thumb = Some(u);
                }
            }
        }
    }
}
