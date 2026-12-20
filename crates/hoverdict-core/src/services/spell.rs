use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

fn encode_query_component(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

pub(crate) fn levenshtein_ascii_ci(a: &str, b: &str) -> usize {
    let aa: Vec<u8> = a.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let bb: Vec<u8> = b.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let (m, n) = (aa.len(), bb.len());
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if aa[i - 1] == bb[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

async fn suggest_youdao(http: &reqwest::Client, q: &str) -> Vec<String> {
    let url = format!(
        "https://dict.youdao.com/suggest?num=5&doctype=json&q={}",
        encode_query_component(q)
    );
    let Ok(Ok(resp)) = tokio::time::timeout(Duration::from_millis(1400), http.get(&url).send()).await else {
        return Vec::new();
    };
    let Ok(Ok(data)) =
        tokio::time::timeout(Duration::from_millis(1000), resp.json::<Value>()).await
    else {
        return Vec::new();
    };
    data.get("data")
        .and_then(|d| d.get("entries"))
        .and_then(|e| e.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("entry").and_then(|v| v.as_str()).map(|s| s.trim().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

async fn suggest_datamuse(http: &reqwest::Client, q: &str) -> Vec<String> {
    let url = format!(
        "https://api.datamuse.com/sug?s={}&max=5",
        encode_query_component(q)
    );
    let Ok(Ok(resp)) = tokio::time::timeout(Duration::from_millis(1400), http.get(&url).send()).await else {
        return Vec::new();
    };
    let Ok(Ok(data)) =
        tokio::time::timeout(Duration::from_millis(1000), resp.json::<Value>()).await
    else {
        return Vec::new();
    };
    data.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("word").and_then(|v| v.as_str()).map(|s| s.trim().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

async fn suggest_bing(http: &reqwest::Client, q: &str) -> Vec<String> {
    let url = format!(
        "https://api.bing.com/osjson.aspx?query={}",
        encode_query_component(q)
    );
    let Ok(Ok(resp)) = tokio::time::timeout(Duration::from_millis(1400), http.get(&url).send()).await else {
        return Vec::new();
    };
    let Ok(Ok(data)) =
        tokio::time::timeout(Duration::from_millis(1000), resp.json::<Value>()).await
    else {
        return Vec::new();
    };
    data.as_array()
        .and_then(|arr| arr.get(1))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Select the best spelling correction from multiple suggestion sources:
/// prefers smallest Levenshtein edit distance (<= 2 and <= 1/3 word length),
/// then cross-service agreement (votes across Youdao / Datamuse / Bing).
pub(crate) fn pick_best_spell_suggestion(word: &str, source_lists: &[Vec<String>]) -> Option<String> {
    let q = word.trim();
    if q.len() < 4 || q.len() > 32 || !q.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut votes: HashMap<String, (usize, usize, String)> = HashMap::new();
    for list in source_lists {
        let mut seen_in_source = std::collections::HashSet::new();
        for raw in list {
            let entry = raw.trim();
            if entry.is_empty()
                || entry.eq_ignore_ascii_case(q)
                || !entry.bytes().all(|b| b.is_ascii_alphabetic())
            {
                continue;
            }
            let dist = levenshtein_ascii_ci(q, entry);
            let max_len = q.len().max(entry.len());
            if dist <= 2 && dist * 3 <= max_len {
                let key = entry.to_ascii_lowercase();
                if seen_in_source.insert(key.clone()) {
                    let e = votes.entry(key).or_insert((dist, 0, entry.to_string()));
                    e.1 += 1;
                }
            }
        }
    }
    votes
        .into_values()
        .min_by_key(|(dist, count, _)| (*dist, usize::MAX - *count))
        .map(|(_, _, surface)| surface)
}

/// Concurrently query Youdao, Datamuse, and Bing Autosuggest for spelling corrections
/// when experimental hover spell-suggestion is enabled.
pub async fn fetch_spell_suggestion(http: &reqwest::Client, word: &str) -> Option<String> {
    let q = word.trim();
    if q.len() < 4 || q.len() > 32 || !q.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let (yd, dm, bg) = tokio::join!(
        suggest_youdao(http, q),
        suggest_datamuse(http, q),
        suggest_bing(http, q),
    );
    pick_best_spell_suggestion(q, &[yd, dm, bg])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spell_picker_prefers_smallest_distance_and_multi_service_consensus() {
        let yd = vec!["internet".into(), "interned".into()];
        let dm = vec!["internet".into(), "internee".into()];
        let bg = vec!["internet explorer".into(), "internet".into()];
        assert_eq!(
            pick_best_spell_suggestion("Internee", &[yd, dm, bg]),
            Some("internet".into())
        );
    }

    #[test]
    fn spell_picker_rejects_distant_or_multiword_suggestions() {
        let list = vec!["completely different".into(), "unrelated".into()];
        assert_eq!(pick_best_spell_suggestion("config", &[list]), None);
    }
}
