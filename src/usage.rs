//! The limit windows of the account, from `agy usage --json`, which costs no call of the model.

use serde_json::Value;
use std::time::Duration;
use sw8_contract::chat::UsageWindow;

/// Empty when Antigravity does not tell, for example with an API key.
pub fn read(limit: Duration) -> Vec<UsageWindow> {
    match crate::agy(&["usage", "--json"], limit) {
        Ok(Some((status, text))) if status.success() => parse(&text),
        _ => vec![],
    }
}

fn parse(text: &str) -> Vec<UsageWindow> {
    // A warning can stand before the JSON.
    let json = text.find('{').map(|at| serde_json::Deserializer::from_str(&text[at..]).into_iter::<Value>());
    let Some(Ok(value)) = json.and_then(|mut all| all.next()) else { return vec![] };
    let all = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let mut windows = vec![];
    for group in all(&value["command"]["data"]["groups"]) {
        for bucket in all(&group["buckets"]) {
            // Not the bucket's own name, which counts what remains.
            let window = match bucket["window"].as_str() {
                Some("5h") => "5 hours",
                window => window.unwrap_or_default(),
            };
            let remaining = bucket["remaining_fraction"].as_f64();
            windows.push(UsageWindow {
                name: format!("{}, {window}", group["name"].as_str().unwrap_or_default()),
                used: remaining.map(|left| ((1.0 - left.clamp(0.0, 1.0)) * 100.0).round() as u8),
                resets: bucket["reset_time"].as_str().and_then(unix),
            });
        }
    }
    windows
}

/// `2026-12-25T10:00:00Z`, as Antigravity writes a time.
pub fn unix(time: &str) -> Option<u64> {
    let time = time.strip_suffix('Z')?;
    let number = |from: usize, to: usize| time.get(from..to)?.parse::<u64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    // Days since 1970, with the year from March on, so that the leap day ends it.
    let year = if month < 3 { year.checked_sub(1)? } else { year };
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (153 * ((month + 9) % 12) + 2) / 5 + day;
    let days = days.checked_sub(719_469)?;
    Some(days * 86_400 + number(11, 13)? * 3600 + number(14, 16)? * 60 + number(17, 19)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_bucket_is_a_window_of_its_group() {
        // The form of `agy usage --json` 1.6.4.
        let text = r#"{"conversation_id":"","status":"SUCCESS","response":"...","usage":{"input_tokens":0},"command":
            {"name":"usage","data":{"description":"...","groups":[
            {"name":"Gemini Models","buckets":[
                {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1,
                    "reset_time":"2026-12-31T15:00:35Z"}]},
            {"name":"Claude and GPT models","buckets":[
                {"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.5}]}]}}}"#;
        let window = |name: &str, used, resets| UsageWindow { name: name.into(), used: Some(used), resets };
        let expected = [
            window("Gemini Models, weekly", 0, Some(1_798_729_235)),
            window("Claude and GPT models, 5 hours", 50, None),
        ];
        assert_eq!(parse(text), expected);
    }
}
