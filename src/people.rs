//! Finding people by name. Slack handles (`name`) are often unrelated to a
//! person's name, so lookups match the real name, display name and email too,
//! and results carry those fields explicitly.
use serde_json::{json, Value};

/// The fields an agent needs to identify a person, from a users.list member.
pub fn compact(u: &Value) -> Value {
    let s = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let real = s(&u["real_name"]).or_else(|| s(&u["profile"]["real_name"]));
    let mut out = json!({"id": u["id"], "name": u["name"]});
    for (key, value) in [
        ("real_name", real),
        ("display_name", s(&u["profile"]["display_name"])),
        ("email", s(&u["profile"]["email"])),
        ("title", s(&u["profile"]["title"])),
        ("tz", s(&u["tz"])),
    ] {
        if let Some(v) = value {
            out[key] = json!(v);
        }
    }
    if is_bot(u) {
        out["is_bot"] = json!(true);
    }
    if u["deleted"] == true {
        out["deleted"] = json!(true);
    }
    out
}

/// Slackbot reports is_bot=false but is a system bot.
pub fn is_bot(u: &Value) -> bool {
    u["is_bot"] == true || u["id"] == "USLACKBOT"
}

pub fn is_active_person(u: &Value) -> bool {
    !is_bot(u) && u["deleted"] != true
}

fn fields(u: &Value) -> [String; 4] {
    let get = |v: &Value| v.as_str().unwrap_or("").to_lowercase();
    let real = if u["real_name"].as_str().unwrap_or("").is_empty() {
        get(&u["profile"]["real_name"])
    } else {
        get(&u["real_name"])
    };
    [
        get(&u["name"]),
        real,
        get(&u["profile"]["display_name"]),
        get(&u["profile"]["email"]),
    ]
}

/// Users matching every whitespace-separated word of `query` in their handle,
/// real name, display name or email, likeliest person first: active people
/// before bots and deactivated accounts, then exact matches on a whole field
/// or the email's local part, then first-name matches, then Slack's order.
pub fn search(users: &[Value], query: &str) -> Vec<Value> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return users.iter().map(compact).collect();
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut ranked: Vec<(u32, &Value)> = users
        .iter()
        .filter_map(|u| {
            let f = fields(u);
            if !words
                .iter()
                .all(|w| f.iter().any(|field| field.contains(w)))
            {
                return None;
            }
            let local = f[3].split('@').next().unwrap_or("");
            let first = format!("{} {}", f[1], f[2]);
            let first = first.split_whitespace().next().unwrap_or("");
            let mut score = if f.contains(&q) || (!local.is_empty() && local == q) {
                0
            } else if first == q {
                1
            } else {
                2
            };
            if !is_active_person(u) {
                score += 100;
            }
            Some((score, u))
        })
        .collect();
    ranked.sort_by_key(|(score, _)| *score);
    ranked.into_iter().map(|(_, u)| compact(u)).collect()
}

/// Active people whose handle, real name, display name or email equals
/// `query` (case-insensitive). Used to resolve a name given to a command.
pub fn exact<'a>(users: &'a [Value], query: &str) -> Vec<&'a Value> {
    let q = query.to_lowercase();
    users
        .iter()
        .filter(|u| is_active_person(u) && fields(u).contains(&q))
        .collect()
}

/// "Alice Smith (U0123456789), …" for an ambiguity error.
pub fn describe(users: &[&Value]) -> String {
    users
        .iter()
        .map(|u| {
            let c = compact(u);
            let label = c["real_name"]
                .as_str()
                .or(c["display_name"].as_str())
                .or(c["name"].as_str())
                .unwrap_or("?")
                .to_string();
            format!("{label} ({})", c["id"].as_str().unwrap_or("?"))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn users() -> Vec<Value> {
        vec![
            json!({"id":"U1","name":"alice.old","real_name":"","deleted":true,"profile":{"real_name":"Alice Smith"}}),
            json!({"id":"U2","name":"alicebot","real_name":"Alice Bot","is_bot":true,"profile":{}}),
            json!({"id":"U3","name":"hello","real_name":"Alice Smith","tz":"Asia/Kolkata","profile":{"display_name":"ally","email":"alice@example.com","title":"Engineer"}}),
            json!({"id":"U4","name":"bob","real_name":"Bob Malice","profile":{}}),
            json!({"id":"U5","name":"carol","real_name":"","profile":{"display_name":"Alice"}}),
            json!({"id":"U6","name":"dave","real_name":"Dave","profile":{}}),
        ]
    }

    fn ids(v: &[Value]) -> String {
        v.iter()
            .map(|u| u["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn compact_keeps_identifying_fields() {
        let c = compact(&users()[2]);
        assert_eq!(
            c,
            json!({"id":"U3","name":"hello","real_name":"Alice Smith","display_name":"ally",
                "email":"alice@example.com","title":"Engineer","tz":"Asia/Kolkata"})
        );
        let gone = compact(&users()[0]);
        assert_eq!(gone["real_name"], "Alice Smith");
        assert_eq!(gone["deleted"], true);
        assert_eq!(compact(&users()[1])["is_bot"], true);
    }

    #[test]
    fn search_ranks_people_first() {
        let u = users();
        assert_eq!(ids(&search(&u, "alice")), "U3,U5,U4,U1,U2");
        assert_eq!(ids(&search(&u, "ALICE smith")), "U3,U1");
        assert_eq!(ids(&search(&u, "smith alice")), "U3,U1");
        assert_eq!(ids(&search(&u, "alice@example.com")), "U3");
        assert_eq!(ids(&search(&u, "hello")), "U3");
        assert_eq!(ids(&search(&u, "zed")), "");
        let first = vec![
            json!({"id":"U1","name":"x1","real_name":"Bob Malice","profile":{}}),
            json!({"id":"U2","name":"x2","real_name":"Alice Smith","profile":{}}),
        ];
        assert_eq!(ids(&search(&first, "alice")), "U2,U1");
    }

    #[test]
    fn exact_ignores_deactivated_and_bots() {
        let u = users();
        let hits = exact(&u, "alice smith");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["id"], "U3");
        assert_eq!(exact(&u, "Alice Bot").len(), 0);
        assert_eq!(exact(&u, "ALLY")[0]["id"], "U3");
        let dup = vec![
            json!({"id":"U7","name":"a","real_name":"Alice","profile":{}}),
            json!({"id":"U8","name":"b","real_name":"Alice","profile":{}}),
        ];
        assert_eq!(describe(&exact(&dup, "alice")), "Alice (U7), Alice (U8)");
    }
}
