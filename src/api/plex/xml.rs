use http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};

#[derive(Debug, Clone)]
pub enum AttrValue {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl AttrValue {
    fn to_xml_escaped(&self) -> String {
        match self {
            AttrValue::Str(s) => escape_xml(s),
            AttrValue::Int(i) => i.to_string(),
            AttrValue::Float(f) => format!("{f:.3}").trim_end_matches('0').trim_end_matches('.').to_string(),
            AttrValue::Bool(b) => if *b { "1" } else { "0" }.to_string(),
        }
    }

    fn to_json(&self) -> Value {
        match self {
            AttrValue::Str(s) => Value::String(s.clone()),
            AttrValue::Int(i) => Value::Number((*i).into()),
            AttrValue::Float(f) => serde_json::Number::from_f64(*f)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            AttrValue::Bool(b) => Value::Bool(*b),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlexNode {
    pub tag: String,
    pub attrs: Vec<(String, AttrValue)>,
    pub children: Vec<PlexNode>,
}

impl PlexNode {
    pub fn new(tag: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            attrs: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn str(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.attrs.push((k.into(), AttrValue::Str(v.into())));
        self
    }

    pub fn opt_str(mut self, k: impl Into<String>, v: Option<impl Into<String>>) -> Self {
        if let Some(val) = v {
            self.attrs.push((k.into(), AttrValue::Str(val.into())));
        }
        self
    }

    pub fn int(mut self, k: impl Into<String>, v: i64) -> Self {
        self.attrs.push((k.into(), AttrValue::Int(v)));
        self
    }

    pub fn opt_int(mut self, k: impl Into<String>, v: Option<i64>) -> Self {
        if let Some(val) = v {
            self.attrs.push((k.into(), AttrValue::Int(val)));
        }
        self
    }

    pub fn opt_float(mut self, k: impl Into<String>, v: Option<f64>) -> Self {
        if let Some(val) = v {
            self.attrs.push((k.into(), AttrValue::Float(val)));
        }
        self
    }

    pub fn bool(mut self, k: impl Into<String>, v: bool) -> Self {
        self.attrs.push((k.into(), AttrValue::Bool(v)));
        self
    }

    pub fn child(mut self, node: PlexNode) -> Self {
        self.children.push(node);
        self
    }

    pub fn children(mut self, nodes: impl IntoIterator<Item = PlexNode>) -> Self {
        self.children.extend(nodes);
        self
    }

    pub fn to_xml_element(&self) -> String {
        let mut s = String::with_capacity(256);
        self.write_xml_to(&mut s);
        s
    }

    pub fn write_xml_to(&self, s: &mut String) {
        s.push('<');
        s.push_str(&self.tag);
        for (k, v) in &self.attrs {
            s.push(' ');
            s.push_str(k);
            s.push_str("=\"");
            s.push_str(&v.to_xml_escaped());
            s.push('"');
        }
        if self.children.is_empty() {
            s.push_str(" />");
        } else {
            s.push('>');
            for ch in &self.children {
                ch.write_xml_to(s);
            }
            s.push_str("</");
            s.push_str(&self.tag);
            s.push('>');
        }
    }

    pub fn to_xml_doc(&self) -> String {
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{}", self.to_xml_element())
    }

    pub fn to_json_value(&self) -> Value {
        let mut map = Map::new();
        for (k, v) in &self.attrs {
            map.insert(k.clone(), v.to_json());
        }
        let mut groups: Map<String, Value> = Map::new();
        for ch in &self.children {
            let entry = groups
                .entry(ch.tag.clone())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(arr) = entry {
                arr.push(ch.to_json_value());
            }
        }
        for (k, v) in groups {
            map.insert(k, v);
        }
        Value::Object(map)
    }
}

pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // 剔除 XML 1.0 非法控制字符，避免严格客户端解析失败
            '\u{00}'..='\u{08}' | '\u{0B}' | '\u{0C}' | '\u{0E}'..='\u{1F}' => {}
            _ => out.push(c),
        }
    }
    out
}

pub fn wants_json(headers: &HeaderMap, query: &std::collections::HashMap<String, String>) -> bool {
    if let Some(fmt) = query.get("X-Plex-Format").or_else(|| query.get("format")) {
        if fmt.eq_ignore_ascii_case("json") {
            return true;
        }
        if fmt.eq_ignore_ascii_case("xml") {
            return false;
        }
    }
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|a| a.to_ascii_lowercase().contains("application/json"))
        .unwrap_or(false)
}

pub fn respond(
    container: PlexNode,
    headers: &HeaderMap,
    query: &std::collections::HashMap<String, String>,
) -> Response {
    let as_json = wants_json(headers, query);
    let (ct, body) = if as_json {
        let mut root = Map::new();
        root.insert(container.tag.clone(), container.to_json_value());
        (
            "application/json; charset=utf-8",
            serde_json::to_string(&Value::Object(root)).unwrap_or_else(|_| "{}".to_string()),
        )
    } else {
        ("application/xml; charset=utf-8", container.to_xml_doc())
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static(ct))
        .header("X-Plex-Protocol", HeaderValue::from_static("1.0"))
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub fn media_container(size: i64) -> PlexNode {
    PlexNode::new("MediaContainer").int("size", size)
}
