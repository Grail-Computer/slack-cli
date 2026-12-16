mod auth;
mod people;
mod slack;
mod watch;
use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use slack::Slack;
use std::{fs, io::Write, path::PathBuf, time::Duration};

const AGENT_FOOTER: &str = "_Sent by Agent_";

/// Appends the agent footer unless the caller opted out with --no-agent-footer.
fn footer(text: String, skip: bool) -> String {
    if skip {
        text
    } else {
        agent_message(text)
    }
}

fn agent_message(text: String) -> String {
    if text.trim_end().ends_with(AGENT_FOOTER) {
        return text;
    }
    format!("{}\n\n{}", text.trim_end(), AGENT_FOOTER)
}

fn normalize_inline_newlines(text: String) -> String {
    text.replace("\\r\\n", "\n").replace("\\n", "\n")
}

#[derive(Parser)]
#[command(
    version,
    about = "Standalone Slack CLI for macOS. Uses your Slack Desktop session; outputs JSON."
)]
struct Cli {
    /// Select a Slack workspace name or team ID when multiple Desktop sessions exist
    #[arg(long, global = true, value_name = "WORKSPACE")]
    workspace: Option<String>,
    /// Compatibility flag: JSON always includes raw timestamps
    #[arg(long = "ts", global = true, hide = true)]
    show_ts: bool,
    /// Compatibility flag: output is always JSON
    #[arg(long, global = true, hide = true)]
    no_emoji: bool,
    /// Do not append the "Sent by Agent" footer to message text (only when the user asks)
    #[arg(long, global = true)]
    no_agent_footer: bool,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Download a private Slack file to a new local path.
    Download { file_id: String, output: PathBuf },
    /// Verify the current account and workspace (never prints credentials)
    Auth {
        #[arg(long)]
        refresh: bool,
    },
    /// List public and private channels
    #[command(alias = "ch")]
    Channels,
    /// List existing direct messages
    #[command(alias = "dm")]
    Dms,
    /// List workspace users, or find people with --query
    #[command(alias = "u")]
    Users {
        /// Find people whose handle, real name, display name or email contains every word;
        /// returns compact results, likeliest active person first
        #[arg(long)]
        query: Option<String>,
    },
    /// Read channel or DM history, newest first
    #[command(alias = "r")]
    Read {
        channel: String,
        #[arg(default_value="20",value_parser=count)]
        count: usize,
        #[arg(long)]
        threads: bool,
        /// Inclusive UTC date boundary, YYYY-MM-DD
        #[arg(long)]
        from: Option<String>,
        /// Exclusive UTC date boundary, YYYY-MM-DD
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Read a thread, oldest first (includes the parent)
    #[command(alias = "t")]
    Thread {
        channel: String,
        ts: String,
        #[arg(default_value="50",value_parser=count)]
        count: usize,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Send a message, optionally as a thread reply
    #[command(alias = "s")]
    Send {
        channel: String,
        #[arg(required_unless_present = "text_file", conflicts_with = "text_file")]
        message: Option<String>,
        #[arg(long)]
        text_file: Option<PathBuf>,
        #[arg(long)]
        thread: Option<String>,
    },
    /// Upload a file, optionally into a thread
    Upload {
        channel: String,
        file: PathBuf,
        #[arg(conflicts_with = "caption_file")]
        caption: Option<String>,
        #[arg(long)]
        caption_file: Option<PathBuf>,
        #[arg(long)]
        thread: Option<String>,
    },
    /// Search messages using Slack search syntax
    Search {
        query: String,
        #[arg(default_value="20",value_parser=count)]
        count: usize,
        #[arg(long,default_value="1",value_parser=clap::value_parser!(u32).range(1..))]
        page: u32,
    },
    /// Add a reaction to a message
    React {
        channel: String,
        ts: String,
        emoji: String,
    },
    /// Channel and DM unread counts
    #[command(alias = "a")]
    Activity,
    /// Unread conversations, excluding muted ones
    #[command(alias = "ur")]
    Unread,
    /// Starred items and VIP users
    #[command(alias = "star")]
    Starred,
    /// Saved-for-later items (Slack's internal API)
    #[command(alias = "sv")]
    Saved {
        #[arg(default_value="20",value_parser=count)]
        count: usize,
        #[arg(long)]
        all: bool,
    },
    /// Pinned messages
    #[command(alias = "pin")]
    Pins { channel: String },
    /// Create a draft: CHANNEL TEXT | thread CHANNEL TS TEXT | user USER TEXT | drop ID
    Draft {
        #[arg(required=true,num_args=1..)]
        args: Vec<String>,
    },
    /// List active drafts
    Drafts,
    /// Wait until a new message arrives in a channel, DM or thread, then print it.
    /// Exits 0 on a match and 6 on --timeout. Run it in the background to be woken.
    Watch {
        /// Channel ID or name, DM ID, or a user (ID or exact name) for your existing DM
        channel: String,
        /// Watch replies to this parent message ts instead of the channel
        #[arg(long)]
        thread: Option<String>,
        /// Only messages newer than this ts; default is when the watch starts
        #[arg(long, default_value = "now")]
        since: String,
        /// Regex the text must match (repeatable; any one matches; case-insensitive)
        #[arg(long = "match")]
        patterns: Vec<String>,
        /// Make --match case-sensitive
        #[arg(long)]
        case_sensitive: bool,
        /// Only messages from this user ID (repeatable)
        #[arg(long)]
        from: Vec<String>,
        /// Also count messages posted by your own account
        #[arg(long)]
        include_self: bool,
        /// Poll interval, minimum 5s
        #[arg(long, default_value = "30s", value_parser = watch::duration)]
        interval: Duration,
        /// Give up after this long and exit 6; 0 waits indefinitely
        #[arg(long, default_value = "0", value_parser = watch::duration)]
        timeout: Duration,
    },
    /// Call a Slack API method; params must be a JSON object. Can mutate Slack.
    Api {
        method: String,
        #[arg(long)]
        params_file: Option<PathBuf>,
    },
}
fn count(s: &str) -> std::result::Result<usize, String> {
    let n = s
        .parse::<usize>()
        .map_err(|_| "Count must be an integer".to_string())?;
    if !(1..=100_000).contains(&n) {
        return Err("Count must be 1–100000".into());
    }
    Ok(n)
}
fn text(inline: Option<String>, path: Option<PathBuf>) -> Result<String> {
    let s = match path {
        Some(p) => fs::read_to_string(p).context("Cannot read text file")?,
        None => normalize_inline_newlines(inline.context("Message text is required")?),
    };
    if s.trim().is_empty() {
        bail!("Message text is empty");
    }
    Ok(s)
}
fn date(s: &str) -> Result<i64> {
    Ok(chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .context("Date must be YYYY-MM-DD")?
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp())
}
fn read_params(
    channel: String,
    from: Option<String>,
    to: Option<String>,
    cursor: Option<String>,
) -> Result<Value> {
    let mut p = json!({"channel":channel,"inclusive":true});
    let oldest = from.as_deref().map(date).transpose()?;
    let latest = to.as_deref().map(date).transpose()?;
    if oldest.zip(latest).is_some_and(|(a, b)| a >= b) {
        bail!("--from must be earlier than --to");
    }
    if let Some(n) = oldest {
        p["oldest"] = json!(n.to_string());
    }
    // Slack inclusive applies to both bounds; subtract one microsecond for an exclusive end.
    if let Some(n) = latest {
        p["latest"] = json!(format!("{}.999999", n - 1));
    }
    if let Some(c) = cursor {
        p["cursor"] = json!(c);
    }
    Ok(p)
}
fn draft_params(channel: String, thread: Option<String>, message: String) -> Value {
    let mut dest = json!({"channel_id":channel});
    if let Some(t) = thread {
        dest["thread_ts"] = json!(t);
        dest["broadcast"] = json!(false);
    }
    json!({"client_msg_id":uuid::Uuid::new_v4().to_string(),"is_from_composer":false,"file_ids":[],"destinations":[dest],"blocks":[{"type":"rich_text","elements":[{"type":"rich_text_section","elements":[{"type":"text","text":message}]}]}]})
}
fn run(cli: Cli) -> Result<Value> {
    // Validate local files and arguments before touching Keychain or the network.
    let skip_footer = cli.no_agent_footer;
    let prepared_text = match &cli.command {
        Command::Send {
            message, text_file, ..
        } => Some(footer(
            text(message.clone(), text_file.clone())?,
            skip_footer,
        )),
        Command::Upload {
            caption,
            caption_file,
            ..
        } if caption.is_some() || caption_file.is_some() => Some(footer(
            text(caption.clone(), caption_file.clone())?,
            skip_footer,
        )),
        _ => None,
    };
    let watch_spec = match &cli.command {
        Command::Watch {
            thread,
            since,
            patterns,
            case_sensitive,
            from,
            interval,
            timeout,
            ..
        } => {
            if *interval < Duration::from_secs(5) {
                bail!("--interval must be at least 5s");
            }
            let since = if since == "now" {
                watch::now_ts()
            } else if watch::parse_ts(since).is_some() {
                since.clone()
            } else {
                bail!("--since must be a Slack ts like 1700000000.000100 or \"now\"");
            };
            if thread
                .as_deref()
                .is_some_and(|t| watch::parse_ts(t).is_none())
            {
                bail!("--thread must be a Slack ts");
            }
            Some(watch::Spec {
                since,
                patterns: watch::patterns(patterns, *case_sensitive)?,
                from: from.clone(),
                self_id: None,
                interval: *interval,
                timeout: *timeout,
            })
        }
        _ => None,
    };
    let params = match &cli.command {
        Command::Api {
            params_file: Some(p),
            ..
        } => {
            let v: Value =
                serde_json::from_slice(&fs::read(p).context("Cannot read params file")?)?;
            if !v.is_object() {
                bail!("API params must be a JSON object");
            }
            Some(v)
        }
        Command::Read {
            channel,
            from,
            to,
            cursor,
            ..
        } => Some(read_params(
            channel.clone(),
            from.clone(),
            to.clone(),
            cursor.clone(),
        )?),
        _ => None,
    };
    let s = Slack::new(
        matches!(cli.command, Command::Auth { refresh: true }),
        cli.workspace.as_deref(),
    )?;
    match cli.command {
        Command::Download{file_id,output}=>s.download(&file_id,&output),
        Command::Auth{..}=>s.api("auth.test",json!({})),
        Command::Channels=>s.list("conversations.list",json!({"types":"public_channel,private_channel","exclude_archived":true}),"channels",100_000),
        Command::Dms=>s.list("conversations.list",json!({"types":"im,mpim","exclude_archived":true}),"channels",100_000),
        Command::Users{query:None}=>s.list("users.list",json!({}),"members",100_000),
        Command::Users{query:Some(q)}=>{
            let all=s.list("users.list",json!({}),"members",100_000)?;
            let users=people::search(all["members"].as_array().context("Missing members")?,&q);
            Ok(json!({"ok":true,"users":users}))
        },
        Command::Watch{channel,thread,include_self,..}=>{
            let mut spec=watch_spec.unwrap();
            let ch=s.resolve(&channel,false)?;
            if !include_self{spec.self_id=s.api("auth.test",json!({}))?["user_id"].as_str().map(str::to_string);}
            let (method,mut p)=match &thread{
                Some(t)=>("conversations.replies",json!({"channel":ch,"ts":t,"oldest":spec.since})),
                None=>("conversations.history",json!({"channel":ch,"oldest":spec.since})),
            };
            p["inclusive"]=json!(false);
            let limit=if spec.timeout.is_zero(){"none".to_string()}else{format!("{}s",spec.timeout.as_secs())};
            eprintln!("slk watch: watching {ch}{} for messages after {} (every {}s, timeout {limit})",thread.as_deref().map(|t|format!(" thread {t}")).unwrap_or_default(),spec.since,spec.interval.as_secs());
            let start=std::time::Instant::now();
            let messages=watch::run(&spec,||Ok(s.list(method,p.clone(),"messages",1000)?["messages"].as_array().cloned().unwrap_or_default()),||start.elapsed(),std::thread::sleep,|l|eprintln!("{l}"))?;
            Ok(json!({"ok":true,"channel":ch,"thread_ts":thread,"since":spec.since,"messages":messages}))
        },
        Command::Read{channel,count,threads,..}=>{
            let ch=s.resolve(&channel,false)?;let mut p=params.unwrap();p["channel"]=json!(ch);
            let mut data=s.list("conversations.history",p,"messages",count)?;
            if threads {for msg in data["messages"].as_array_mut().context("Missing messages")?{if msg["reply_count"].as_u64().unwrap_or(0)>0 {msg["thread"]=s.list("conversations.replies",json!({"channel":ch,"ts":msg["ts"]}),"messages",100_000)?;}}}
            Ok(data)
        },
        Command::Thread{channel,ts,count,cursor}=>{let mut p=json!({"channel":s.resolve(&channel,false)?,"ts":ts});if let Some(c)=cursor{p["cursor"]=json!(c);}s.list("conversations.replies",p,"messages",count)},
        Command::Send{channel,thread,..}=>{
            let mut p=json!({"channel":s.resolve(&channel,true)?,"text":prepared_text.unwrap()});if let Some(t)=thread{p["thread_ts"]=json!(t);}
            let mut sent=s.api("chat.postMessage",p)?;
            // Best-effort: the message is already posted, so a failed lookup must not look like a failed send.
            if let Ok(link)=s.api("chat.getPermalink",json!({"channel":sent["channel"],"message_ts":sent["ts"]})){sent["permalink"]=link["permalink"].clone();}
            Ok(sent)
        },
        Command::Upload{channel,file,thread,..}=>s.upload(&s.resolve(&channel,true)?,&file,prepared_text,thread),
        Command::Search{query,count,page}=>{if count>100{bail!("Slack search supports at most 100 results per page; use --page");}s.api("search.messages",json!({"query":query,"count":count,"page":page,"sort":"timestamp","sort_dir":"desc"}))},
        Command::React{channel,ts,emoji}=>s.api("reactions.add",json!({"channel":s.resolve(&channel,false)?,"timestamp":ts,"name":emoji.trim_matches(':')})),
        Command::Pins{channel}=>s.api("pins.list",json!({"channel":s.resolve(&channel,false)?})),
        Command::Activity=>s.api("client.counts",json!({})),
        Command::Unread=>{
            let counts=s.api("client.counts",json!({}))?;let prefs=s.api("users.prefs.get",json!({}))?;
            let notifications:Value=serde_json::from_str(prefs["prefs"]["all_notifications_prefs"].as_str().unwrap_or("{}")).context("Invalid notification prefs")?;
            let muted=prefs["prefs"]["muted_channels"].as_str().unwrap_or("");
            let items:Vec<_>=["channels","ims","mpims"].iter().flat_map(|key|counts[key].as_array().into_iter().flatten()).filter(|c|{
                let id=c["id"].as_str().unwrap_or("");let mute=notifications["channels"][id]["muted"]==true||muted.split(',').any(|m|m==id);
                !mute&&(c["has_unreads"]==true||c["mention_count"].as_u64().unwrap_or(0)>0)
            }).cloned().collect();Ok(json!({"ok":true,"conversations":items}))
        },
        Command::Starred=>{let stars=s.api("stars.list",json!({"count":100}))?;let prefs=s.api("users.prefs.get",json!({}))?;Ok(json!({"ok":true,"stars":stars,"vip_users":prefs["prefs"]["vip_users"]}))},
        Command::Saved{count,all}=>{let mut data=s.api("saved.list",json!({"count":count}))?;if !all{if let Some(items)=data["saved_items"].as_array_mut(){items.retain(|i|i["state"]!="completed");}}Ok(data)},
        Command::Drafts=>{let mut d=s.api("drafts.list",json!({}))?;if let Some(ds)=d["drafts"].as_array_mut(){ds.retain(|d|d["is_deleted"]!=true&&d["is_sent"]!=true);}Ok(d)},
        Command::Draft{args}=>{
            let (channel,thread,message)=match args[0].as_str(){
                "drop"=>{if args.len()!=2{bail!("Usage: slk draft drop ID");}let ds=s.api("drafts.list",json!({}))?;let d=ds["drafts"].as_array().context("Missing drafts")?.iter().find(|d|d["id"].as_str()==Some(&args[1])).context("Draft not found")?;return s.api("drafts.delete",json!({"draft_id":args[1],"client_last_updated_ts":d["last_updated_ts"]}));},
                "thread"=>{if args.len()<4{bail!("Usage: slk draft thread CHANNEL TS TEXT");}(&args[1],Some(args[2].clone()),args[3..].join(" "))},
                "user"=>{if args.len()<3{bail!("Usage: slk draft user USER TEXT");}(&args[1],None,args[2..].join(" "))},
                _=>{if args.len()<2{bail!("Usage: slk draft CHANNEL TEXT");}(&args[0],None,args[1..].join(" "))},
            };
            let msg=text(Some(message),None)?;s.api("drafts.create",draft_params(s.resolve(channel,true)?,thread,msg))
        },
        Command::Api{method,..}=>{
            let mut p=params.unwrap_or(json!({}));
            if method == "chat.postMessage" && !skip_footer {
                if let Some(message) = p["text"].as_str() {
                    p["text"] = json!(agent_message(message.to_string()));
                }
            }
            s.api(&method,p)
        },
    }
}
fn main() {
    match run(Cli::parse()) {
        Ok(v) => {
            if let Err(e) = writeln!(std::io::stdout(), "{v}") {
                if e.kind() != std::io::ErrorKind::BrokenPipe {
                    std::process::exit(1);
                }
            }
        }
        Err(e) => {
            eprintln!("{}", json!({"ok":false,"error":format!("{e:#}")}));
            let code = if e.downcast_ref::<watch::Timeout>().is_some() {
                watch::EXIT_TIMEOUT
            } else {
                1
            };
            std::process::exit(code);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_ts_flag_does_not_collide_with_thread_timestamp() {
        let cli =
            Cli::try_parse_from(["slk", "thread", "C12345678", "1.0", "100", "--ts"]).unwrap();
        assert!(cli.show_ts);
        assert!(matches!(cli.command, Command::Thread { ts, count: 100, .. } if ts == "1.0"));
        assert!(Cli::try_parse_from(["slk", "react", "C12345678", "1.0", "eyes"]).is_ok());
    }
    #[test]
    fn validates_count_and_dates() {
        assert!(count("0").is_err());
        assert!(count("100001").is_err());
        assert!(date("tomorrow").is_err());
        assert!(read_params(
            "C1".into(),
            Some("2026-01-02".into()),
            Some("2026-01-01".into()),
            None
        )
        .is_err());
        let p = read_params(
            "C1".into(),
            Some("2026-01-01".into()),
            Some("2026-01-02".into()),
            None,
        )
        .unwrap();
        assert_eq!(p["oldest"], "1767225600");
        assert_eq!(p["latest"], "1767311999.999999");
    }
    #[test]
    fn multiline_and_draft_thread_payload() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("message.txt");
        fs::write(&p, "one\ntwo\n").unwrap();
        let msg = text(None, Some(p)).unwrap();
        assert_eq!(msg, "one\ntwo\n");
        let d = draft_params("C1".into(), Some("1.0".into()), msg);
        assert_eq!(d["destinations"][0]["thread_ts"], "1.0");
        assert_eq!(
            d["blocks"][0]["elements"][0]["elements"][0]["text"],
            "one\ntwo\n"
        );
    }
    #[test]
    fn agent_footer_is_distinguished_and_not_duplicated() {
        assert_eq!(agent_message("hello".into()), "hello\n\n_Sent by Agent_");
        assert_eq!(
            agent_message("hello\n\n_Sent by Agent_".into()),
            "hello\n\n_Sent by Agent_"
        );
    }
    #[test]
    fn no_agent_footer_is_global_and_skips_the_footer() {
        for args in [
            vec!["slk", "--no-agent-footer", "send", "C12345678", "hi"],
            vec!["slk", "send", "C12345678", "hi", "--no-agent-footer"],
            vec!["slk", "upload", "C12345678", "a.png", "--no-agent-footer"],
            vec!["slk", "api", "chat.postMessage", "--no-agent-footer"],
        ] {
            assert!(
                Cli::try_parse_from(&args).unwrap().no_agent_footer,
                "{args:?}"
            );
        }
        assert!(
            !Cli::try_parse_from(["slk", "send", "C12345678", "hi"])
                .unwrap()
                .no_agent_footer
        );
        assert_eq!(footer("hello".into(), true), "hello");
        assert_eq!(footer("hello".into(), false), "hello\n\n_Sent by Agent_");
    }
    #[test]
    fn watch_and_user_query_arguments() {
        let c = Cli::try_parse_from([
            "slk",
            "watch",
            "C12345678",
            "--thread",
            "1.0",
            "--match",
            "done",
            "--match",
            "shipped",
            "--from",
            "U1",
            "--timeout",
            "110m",
        ])
        .unwrap();
        assert!(
            matches!(c.command, Command::Watch { ref channel, ref thread, ref since, ref patterns, ref from, include_self: false, interval, timeout, .. }
            if channel == "C12345678" && thread.as_deref() == Some("1.0") && since == "now"
            && patterns.len() == 2 && from == &["U1".to_string()]
            && interval == Duration::from_secs(30) && timeout == Duration::from_secs(6600))
        );
        assert!(Cli::try_parse_from(["slk", "watch", "C12345678", "--timeout", "soon"]).is_err());
        let u = Cli::try_parse_from(["slk", "u", "--query", "alice smith"]).unwrap();
        assert!(matches!(u.command, Command::Users { query: Some(ref q) } if q == "alice smith"));
        assert!(matches!(
            Cli::try_parse_from(["slk", "users"]).unwrap().command,
            Command::Users { query: None }
        ));
    }
    #[test]
    fn watch_rejects_bad_arguments_before_authenticating() {
        // run() validates these before Slack::new touches Keychain or the network.
        for (args, expected) in [
            (vec!["--interval", "1s"], "--interval must be at least 5s"),
            (vec!["--since", "yesterday"], "--since must be a Slack ts"),
            (vec!["--thread", "abc"], "--thread must be a Slack ts"),
            (vec!["--match", "("], "--match \"(\""),
        ] {
            let full = [vec!["slk", "watch", "C12345678"], args].concat();
            let err = run(Cli::try_parse_from(&full).unwrap()).unwrap_err();
            assert!(format!("{err:#}").contains(expected), "{full:?}: {err:#}");
        }
    }
    #[test]
    fn inline_escaped_newlines_become_real_newlines() {
        assert_eq!(text(Some("one\\ntwo".into()), None).unwrap(), "one\ntwo");
        assert_eq!(text(Some("one\ntwo".into()), None).unwrap(), "one\ntwo");
    }
    #[test]
    fn cli_enforces_text_source_and_keeps_search_count_out_of_query() {
        assert!(Cli::try_parse_from(["slk", "send", "general"]).is_err());
        assert!(
            Cli::try_parse_from(["slk", "send", "general", "hello", "--text-file", "a"]).is_err()
        );
        let c = Cli::try_parse_from(["slk", "search", "build failed", "5"]).unwrap();
        assert!(matches!(c.command,Command::Search{query,count:5,..} if query=="build failed"));
    }
}
