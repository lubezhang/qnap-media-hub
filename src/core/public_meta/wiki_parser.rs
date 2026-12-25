use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;

use crate::db::PersonEntry;

#[derive(Debug, Clone)]
pub struct WikiPersonEntry {
    pub person: PersonEntry,
    pub wiki_title: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WikiCreditsParsed {
    pub people: Vec<WikiPersonEntry>,
    pub studios: Vec<String>,
    pub runtime_minutes: Option<i64>,
}

fn re_ref_paired() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<ref\b[^>]*>.*?</ref>").unwrap())
}
fn re_ref_self() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<ref\b[^>]*/\s*>").unwrap())
}
fn re_html_comment() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap())
}
fn re_small_tpl() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)\{\{\s*small\s*\|([^{}]*)\}\}").unwrap())
}
fn re_wiki_link() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\[([^\[\]|]+)(?:\|([^\[\]]+))?\]\]").unwrap())
}
fn re_lang_paren() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[（(]\s*(?:普通话|普通話|国语|國語|粤语|粵語|台语|臺語|英语|英語|日语|日語|韩语|韓語|中文|配音|声优|聲優|原声|原聲|Mandarin|Cantonese|English|Japanese|Korean|voice)\s*[）)]")
            .unwrap()
    })
}
fn re_heading() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(={2,4})\s*([^=]+?)\s*={2,4}\s*$").unwrap())
}
fn re_br_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)<br\s*/?>").unwrap())
}
fn re_html_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap())
}
fn re_runtime_num() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\d{1,3})\s*(?:分钟|分鐘|min|minutes)").unwrap())
}

fn strip_wiki_noise(raw: &str) -> String {
    let s = re_html_comment().replace_all(raw, "");
    let s = re_ref_paired().replace_all(&s, "");
    let s = re_ref_self().replace_all(&s, "");
    let s = re_small_tpl().replace_all(&s, "$1");
    s.into_owned()
}

fn strip_simple_templates(input: &str) -> String {
    // 迭代去掉最内层不含关键文字的 cite/efn 模板，保留 plainlist/普通列表内容
    let mut s = input.to_string();
    static RE_INNER: OnceLock<Regex> = OnceLock::new();
    let re_inner = RE_INNER.get_or_init(|| Regex::new(r"\{\{([^{}]*)\}\}").unwrap());
    for _ in 0..5 {
        let next = re_inner.replace_all(&s, |caps: &regex::Captures| {
            let body = caps[1].trim();
            let lower = body.to_ascii_lowercase();
            if lower.starts_with("cite ")
                || lower.starts_with("efn")
                || lower.starts_with("note")
                || lower.starts_with("short description")
            {
                return String::new();
            }
            if let Some(rest) = body
                .strip_prefix("普通列表|")
                .or_else(|| body.strip_prefix("Plainlist|"))
                .or_else(|| body.strip_prefix("plainlist|"))
                .or_else(|| body.strip_prefix("Plain list|"))
                .or_else(|| body.strip_prefix("plain list|"))
                .or_else(|| body.strip_prefix("Unbulleted list|"))
                .or_else(|| body.strip_prefix("unbulleted list|"))
                .or_else(|| body.strip_prefix("ubl|"))
            {
                return rest.replace('|', "\n* ");
            }
            if let Some(pos) = body.find('|') {
                let first = body[..pos].trim().to_ascii_lowercase();
                if first == "lang" || first == "small" || first == "link" {
                    return body[pos + 1..]
                        .split('|')
                        .next_back()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                }
            }
            String::new()
        });
        if next == s {
            break;
        }
        s = next.into_owned();
    }
    s
}

/// 展开维基链接并同时返回 `(纯文本, 首个有效条目标题)`
fn extract_wiki_text_and_title(raw: &str) -> (String, Option<String>) {
    let mut first_title: Option<String> = None;
    let replaced = re_wiki_link().replace_all(raw, |caps: &regex::Captures| {
        let target = caps[1].trim();
        let display = caps.get(2).map(|m| m.as_str().trim()).unwrap_or(target);
        if first_title.is_none()
            && !target.is_empty()
            && !target.starts_with('#')
            && !target.contains(':')
        {
            first_title = Some(target.to_string());
        }
        display.to_string()
    });
    let no_html = re_html_tag().replace_all(&replaced, "");
    let cleaned = no_html
        .replace("'''", "")
        .replace("''", "")
        .replace("&nbsp;", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (cleaned, first_title)
}

fn is_valid_person_name(name: &str) -> bool {
    let t = name.trim();
    if t.is_empty() || t.chars().count() > 40 {
        return false;
    }
    if t.chars().all(|c| c.is_ascii_digit() || c.is_ascii_punctuation() || c.is_whitespace()) {
        return false;
    }
    true
}

fn clean_role_text(raw: &str) -> Option<String> {
    let (txt, _) = extract_wiki_text_and_title(raw);
    let trimmed = txt
        .trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '：' | ':' | '-' | '—' | '–' | '，' | ',' | '；' | ';' | '。')
        })
        .to_string();
    if trimmed.is_empty() {
        return None;
    }
    // 英文长句角色说明截断到首个逗号/分号/句号之前
    let concise = if let Some(pos) = trimmed.find([',', ';', '。']) {
        let head = trimmed[..pos].trim();
        if head.is_empty() {
            trimmed.as_str()
        } else {
            head
        }
    } else {
        trimmed.as_str()
    };
    let final_s = concise.trim();
    if final_s.is_empty() || final_s.chars().count() > 50 {
        None
    } else {
        Some(final_s.to_string())
    }
}

fn parse_actor_segment(actor_raw: &str) -> Option<(String, Option<String>)> {
    // 多语配音行（如「吕艳婷（普通话）；馮詠恩（粤语）」）取首段
    let first_seg = actor_raw
        .split(['；', ';'])
        .next()
        .unwrap_or(actor_raw)
        .trim();
    let without_lang = re_lang_paren().replace_all(first_seg, "");
    let (txt, title) = extract_wiki_text_and_title(&without_lang);
    let name = txt
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '•' | '·' | '：' | ':' | '、'))
        .to_string();
    if !is_valid_person_name(&name) {
        return None;
    }
    // 去除结尾仍残余的空括号
    let name_clean = name
        .trim_end_matches("（）")
        .trim_end_matches("()")
        .trim()
        .to_string();
    if !is_valid_person_name(&name_clean) {
        return None;
    }
    Some((name_clean, title))
}

fn is_cast_heading(heading: &str) -> bool {
    let h = heading.trim().to_ascii_lowercase();
    const ZH_KEYS: &[&str] = &[
        "演员", "演員", "主演", "配音", "声优", "聲優", "角色", "登场人物", "登場人物", "演职员", "演職員",
    ];
    if ZH_KEYS.iter().any(|k| heading.contains(k)) {
        return true;
    }
    matches!(
        h.as_str(),
        "cast" | "voice cast" | "main cast" | "starring" | "cast and characters"
    ) || h.contains("voice cast")
        || h.contains("cast list")
}

fn parse_cast_bullet_line(line: &str) -> Option<WikiPersonEntry> {
    let body = line.trim().trim_start_matches('*').trim();
    if body.is_empty() || body.starts_with('{') || body.starts_with('|') {
        return None;
    }
    let clean_body = strip_simple_templates(body);

    // 中文常见配音/饰演分隔词
    const ZH_SEPS: &[&str] = &["声演", "聲演", "配音", "饰演", "飾演", "扮演", "饰", "飾"];
    for sep in ZH_SEPS {
        if let Some(pos) = clean_body.find(sep) {
            let left = clean_body[..pos].trim();
            let right = clean_body[pos + sep.len()..].trim();
            // 排除诸如「配音：xxx」的反序标签或整句描述
            if left.is_empty() || left.contains("。") {
                continue;
            }
            if let Some((name, wiki_title)) = parse_actor_segment(left) {
                let role = clean_role_text(right);
                return Some(WikiPersonEntry {
                    person: PersonEntry {
                        name,
                        role,
                        person_type: "Actor".to_string(),
                        thumb: None,
                    },
                    wiki_title,
                });
            }
        }
    }

    // 英文 "Actor as Role"
    if let Some(pos) = clean_body.find(" as ") {
        let left = clean_body[..pos].trim();
        let right = clean_body[pos + 4..].trim();
        if !left.is_empty() && left.chars().count() <= 60 {
            if let Some((name, wiki_title)) = parse_actor_segment(left) {
                let role = clean_role_text(right);
                return Some(WikiPersonEntry {
                    person: PersonEntry {
                        name,
                        role,
                        person_type: "Actor".to_string(),
                        thumb: None,
                    },
                    wiki_title,
                });
            }
        }
    }

    // 中文冒号 / 破折号格式：「[[演员]]：角色」或「[[演员]] - 角色」
    for sep in ["：", " - ", " — ", " – "] {
        if let Some(pos) = clean_body.find(sep) {
            let left = clean_body[..pos].trim();
            let right = clean_body[pos + sep.len()..].trim();
            if left.is_empty() || left.contains("。") || right.is_empty() {
                continue;
            }
            if let Some((name, wiki_title)) = parse_actor_segment(left) {
                let role = clean_role_text(right);
                return Some(WikiPersonEntry {
                    person: PersonEntry {
                        name,
                        role,
                        person_type: "Actor".to_string(),
                        thumb: None,
                    },
                    wiki_title,
                });
            }
        }
    }

    None
}

fn parse_cast_wikitable(lines: &[&str]) -> Vec<WikiPersonEntry> {
    let mut out = Vec::new();
    let mut actor_col: Option<usize> = None;
    let mut role_col: Option<usize> = None;
    let mut in_table = false;
    let mut cur_cells: Vec<String> = Vec::new();

    let flush_row = |cells: &mut Vec<String>,
                     actor_col: Option<usize>,
                     role_col: Option<usize>,
                     out: &mut Vec<WikiPersonEntry>| {
        if cells.is_empty() {
            return;
        }
        let Some(ac) = actor_col else {
            cells.clear();
            return;
        };
        if let Some(actor_raw) = cells.get(ac) {
            let actor_clean = re_br_tag().replace_all(actor_raw, "；");
            if let Some((name, wiki_title)) = parse_actor_segment(&actor_clean) {
                let role = role_col
                    .and_then(|rc| cells.get(rc))
                    .and_then(|r| clean_role_text(r));
                out.push(WikiPersonEntry {
                    person: PersonEntry {
                        name,
                        role,
                        person_type: "Actor".to_string(),
                        thumb: None,
                    },
                    wiki_title,
                });
            }
        }
        cells.clear();
    };

    for raw in lines {
        let line = raw.trim();
        if line.starts_with("{|") {
            in_table = true;
            actor_col = None;
            role_col = None;
            cur_cells.clear();
            continue;
        }
        if !in_table {
            continue;
        }
        if line.starts_with("|}") {
            flush_row(&mut cur_cells, actor_col, role_col, &mut out);
            in_table = false;
            continue;
        }
        if line.starts_with("|-") {
            flush_row(&mut cur_cells, actor_col, role_col, &mut out);
            continue;
        }
        if line.starts_with('!') && actor_col.is_none() {
            let header_line = line.trim_start_matches('!');
            let headers: Vec<&str> = header_line.split("!!").collect();
            for (idx, h) in headers.iter().enumerate() {
                let ht = h.trim().to_ascii_lowercase();
                if ht.contains("演员")
                    || ht.contains("演員")
                    || ht.contains("配音")
                    || ht.contains("声优")
                    || ht.contains("actor")
                    || ht.contains("cast")
                {
                    if actor_col.is_none() {
                        actor_col = Some(idx);
                    }
                } else if (ht.contains("角色")
                    || ht.contains("人物")
                    || ht.contains("character")
                    || ht.contains("role"))
                    && role_col.is_none() {
                        role_col = Some(idx);
                    }
            }
            continue;
        }
        if line.starts_with('|') && !line.starts_with("|+") {
            let content = line.trim_start_matches('|');
            for cell in content.split("||") {
                // 去除单元格样式前缀如 `rowspan="2" | 文本`
                let val = if let Some(pipe_pos) = cell.find('|') {
                    let prefix = &cell[..pipe_pos];
                    if prefix.contains('=') || prefix.contains("style") || prefix.contains("align")
                    {
                        cell[pipe_pos + 1..].trim()
                    } else {
                        cell.trim()
                    }
                } else {
                    cell.trim()
                };
                cur_cells.push(val.to_string());
            }
        }
    }
    flush_row(&mut cur_cells, actor_col, role_col, &mut out);
    out
}

fn extract_infobox_fields(wikitext: &str) -> HashMap<String, String> {
    let mut fields = HashMap::new();
    let lower = wikitext.to_ascii_lowercase();
    let start_pos = wikitext
        .find("{{电影信息框")
        .or_else(|| wikitext.find("{{電影資訊框"))
        .or_else(|| lower.find("{{infobox film"))
        .or_else(|| lower.find("{{infobox movie"));
    let Some(start) = start_pos else {
        return fields;
    };
    let rest = &wikitext[start..];
    let bytes = rest.as_bytes();
    let mut depth = 0i32;
    let mut end = rest.len();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'}' && bytes[i + 1] == b'}' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                end = i - 2;
                break;
            }
        } else {
            i += 1;
        }
    }
    let inner = &rest[..end];
    let mut cur_key: Option<String> = None;
    let mut cur_val = String::new();
    let mut tpl_depth = 0i32;

    let flush = |k: &mut Option<String>, v: &mut String, map: &mut HashMap<String, String>| {
        if let Some(key) = k.take() {
            let trimmed = v.trim().to_string();
            if !trimmed.is_empty() {
                map.entry(key).or_insert(trimmed);
            }
        }
        v.clear();
    };

    for line in inner.lines().skip(1) {
        let trimmed = line.trim();
        if tpl_depth == 0 && trimmed.starts_with('|') {
            if let Some(eq_pos) = trimmed.find('=') {
                flush(&mut cur_key, &mut cur_val, &mut fields);
                let k = trimmed[1..eq_pos].trim().to_ascii_lowercase();
                let v = trimmed[eq_pos + 1..].trim();
                cur_key = Some(k);
                cur_val.push_str(v);
                cur_val.push('\n');
                tpl_depth += v.matches("{{").count() as i32;
                tpl_depth -= v.matches("}}").count() as i32;
                if tpl_depth < 0 {
                    tpl_depth = 0;
                }
                continue;
            }
        }
        if cur_key.is_some() {
            cur_val.push_str(line);
            cur_val.push('\n');
            tpl_depth += line.matches("{{").count() as i32;
            tpl_depth -= line.matches("}}").count() as i32;
            if tpl_depth < 0 {
                tpl_depth = 0;
            }
        }
    }
    flush(&mut cur_key, &mut cur_val, &mut fields);
    fields
}

fn split_infobox_list(raw: &str) -> Vec<(String, Option<String>)> {
    let cleaned = strip_simple_templates(raw);
    let with_nl = re_br_tag().replace_all(&cleaned, "\n");
    let mut out = Vec::new();
    for part in with_nl.split(['\n', '、', '；', ';']) {
        let item = part.trim().trim_start_matches('*').trim();
        if item.is_empty() {
            continue;
        }
        let (txt, title) = extract_wiki_text_and_title(item);
        let name = txt.trim().to_string();
        if !is_valid_person_name(&name) {
            continue;
        }
        out.push((name, title));
    }
    out
}

/// 纯 Rust 解析中文/英文维基百科电影 wikitext 中的演职员表、主创、制片商和片长
pub fn parse_wikipedia_credits(wikitext: &str) -> WikiCreditsParsed {
    let cleaned = strip_wiki_noise(wikitext);
    let mut parsed = WikiCreditsParsed::default();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    let push_entry = |name: String,
                      role: Option<String>,
                      person_type: &str,
                      wiki_title: Option<String>,
                      out: &mut Vec<WikiPersonEntry>,
                      seen: &mut HashSet<(String, String)>| {
        let key = (person_type.to_string(), name.to_lowercase());
        if !seen.insert(key) {
            return;
        }
        out.push(WikiPersonEntry {
            person: PersonEntry {
                name,
                role,
                person_type: person_type.to_string(),
                thumb: None,
            },
            wiki_title,
        });
    };

    // 1) 解析演职员/配音员章节
    let lines: Vec<&str> = cleaned.lines().collect();
    let mut i = 0usize;
    let mut section_actors: Vec<WikiPersonEntry> = Vec::new();
    while i < lines.len() {
        if let Some(cap) = re_heading().captures(lines[i].trim()) {
            let level = cap[1].len();
            let title = cap[2].trim();
            if is_cast_heading(title) {
                let start = i + 1;
                let mut end = lines.len();
                let mut j = start;
                while j < lines.len() {
                    if let Some(sub_cap) = re_heading().captures(lines[j].trim()) {
                        let sub_level = sub_cap[1].len();
                        if sub_level <= level {
                            end = j;
                            break;
                        }
                    }
                    j += 1;
                }
                let slice = &lines[start..end];
                // 优先无序列表
                for &ln in slice {
                    let lt = ln.trim();
                    if lt.starts_with('*') {
                        if let Some(entry) = parse_cast_bullet_line(lt) {
                            section_actors.push(entry);
                        }
                    }
                }
                // 列表为空时尝试 Wikitable
                if section_actors.is_empty() {
                    section_actors.extend(parse_cast_wikitable(slice));
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    for entry in section_actors {
        push_entry(
            entry.person.name,
            entry.person.role,
            "Actor",
            entry.wiki_title,
            &mut parsed.people,
            &mut seen,
        );
        if parsed
            .people
            .iter()
            .filter(|p| p.person.person_type == "Actor")
            .count()
            >= 30
        {
            break;
        }
    }

    // 2) 解析 Infobox 补充主创、制片商、片长及无演职员章节时的主演
    let infobox = extract_infobox_fields(&cleaned);
    let get_any = |keys: &[&str]| -> Option<&str> {
        keys.iter()
            .find_map(|k| infobox.get(*k).map(String::as_str))
    };

    if let Some(dir_raw) = get_any(&["导演", "導演", "director"]) {
        for (name, title) in split_infobox_list(dir_raw).into_iter().take(5) {
            push_entry(
                name,
                Some("Director".to_string()),
                "Director",
                title,
                &mut parsed.people,
                &mut seen,
            );
        }
    }
    if let Some(wri_raw) = get_any(&["编剧", "編劇", "writer", "screenplay", "剧本"]) {
        for (name, title) in split_infobox_list(wri_raw).into_iter().take(5) {
            push_entry(
                name,
                Some("Writer".to_string()),
                "Writer",
                title,
                &mut parsed.people,
                &mut seen,
            );
        }
    }
    if let Some(pro_raw) = get_any(&["制片", "製片", "监制", "監製", "producer"]) {
        for (name, title) in split_infobox_list(pro_raw).into_iter().take(3) {
            push_entry(
                name,
                Some("Producer".to_string()),
                "Producer",
                title,
                &mut parsed.people,
                &mut seen,
            );
        }
    }
    let has_actor = parsed
        .people
        .iter()
        .any(|p| p.person.person_type == "Actor");
    if !has_actor {
        if let Some(star_raw) = get_any(&["主演", "starring"]) {
            for (name, title) in split_infobox_list(star_raw).into_iter().take(15) {
                push_entry(name, None, "Actor", title, &mut parsed.people, &mut seen);
            }
        }
    }
    if let Some(studio_raw) = get_any(&["制片商", "製片商", "studio", "production companies"]) {
        for (name, _) in split_infobox_list(studio_raw).into_iter().take(4) {
            if !parsed.studios.contains(&name) {
                parsed.studios.push(name);
            }
        }
    }
    if let Some(rt_raw) = get_any(&["片长", "片長", "runtime"]) {
        if let Some(cap) = re_runtime_num().captures(rt_raw) {
            parsed.runtime_minutes = cap[1].parse::<i64>().ok();
        }
    }

    parsed
}

