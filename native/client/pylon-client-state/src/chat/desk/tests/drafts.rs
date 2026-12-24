use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::super::*;
use super::support::id;

const DAY: u64 = 24 * 60 * 60 * 1000;
/// 2026-12-10T09:00:00Z.
const NOW: u64 = 1_796_893_200_000;

fn draft(text: &str, ts: u64, reply: Option<u64>) -> Draft {
    Draft {
        text: text.to_owned(),
        reply_to: reply.map(id),
        saved_at_ms: ts,
    }
}

fn drafts(entries: &[(&str, Draft)]) -> Drafts {
    entries
        .iter()
        .map(|(channel, draft)| ((*channel).to_owned(), draft.clone()))
        .collect()
}

fn read(bytes: &[u8]) -> DraftFile {
    serde_json::from_slice(bytes).unwrap_or_default()
}

fn write(file: &DraftFile) -> Vec<u8> {
    serde_json::to_vec(file).unwrap()
}

fn load(text: &str, now: u64) -> DraftFile {
    load_drafts(read(text.as_bytes()), now)
}

/// A store beside a disk and a clock moved by hand.
struct Setup {
    store: DraftStore,
    disk: Option<Vec<u8>>,
    writes: u32,
    disk_full: bool,
    now: u64,
}

impl Setup {
    fn new(disk: Option<Vec<u8>>) -> Self {
        Self::started_at(disk, NOW)
    }

    fn started_at(disk: Option<Vec<u8>>, now: u64) -> Self {
        let file = disk.as_deref().map(read).unwrap_or_default();
        Self {
            store: DraftStore::load(file, now),
            disk,
            writes: 0,
            disk_full: false,
            now,
        }
    }

    fn save(&mut self, file: Option<DraftFile>) {
        if let Some(file) = file
            && !self.disk_full
        {
            self.writes += 1;
            self.disk = Some(write(&file));
        }
    }

    fn scope(&mut self, scope: Option<&str>) {
        let file = self.store.set_scope(scope.map(str::to_owned), self.now);
        self.save(file);
    }

    fn text(&mut self, channel: &str, text: &str) {
        self.store.set_text(channel, text, self.now);
    }

    fn reply(&mut self, channel: &str, reply: Option<u64>) {
        self.store.set_reply(channel, reply.map(id), self.now);
    }

    fn clear(&mut self, channel: &str) {
        self.store.clear(channel, self.now);
        let file = self.store.take_due(self.now);
        self.save(file);
    }

    fn flush(&mut self) {
        let file = self.store.flush(self.now);
        self.save(file);
    }

    fn fire_timer(&mut self) {
        if let Some(at) = self.store.next_save_ms() {
            let file = self.store.take_due(at);
            self.save(file);
        }
    }

    fn pending_delay(&self) -> Option<u64> {
        self.store.next_save_ms().map(|at| at - self.now)
    }

    fn get(&self, channel: &str) -> Option<Draft> {
        self.store.get(channel).cloned()
    }

    fn stored(&self) -> BTreeMap<String, Drafts> {
        self.disk.as_deref().map(read).unwrap_or_default().0
    }
}

fn file(scopes: &[(&str, Drafts)]) -> DraftFile {
    DraftFile(
        scopes
            .iter()
            .map(|(scope, drafts)| ((*scope).to_owned(), drafts.clone()))
            .collect(),
    )
}

#[test]
fn a_draft_put_and_written_loads_back_the_same() {
    let put = put_draft(&Drafts::new(), "c1", "hello <@2>", Some(id(1001)), NOW);
    let written = write(&file(&[("scope-a", put)]));
    assert_eq!(
        load_drafts(read(&written), NOW),
        file(&[(
            "scope-a",
            drafts(&[("c1", draft("hello <@2>", NOW, Some(1001)))])
        )])
    );
}

#[test]
fn the_store_writes_after_a_pause_and_a_new_store_reads_it_back() {
    let mut t = Setup::new(None);
    t.scope(Some("a"));
    t.text("c1", "half a thought");
    assert_eq!(t.writes, 0);
    assert_eq!(t.pending_delay(), Some(DRAFT_WRITE_DELAY_MS));
    assert_eq!(t.store.take_due(NOW + DRAFT_WRITE_DELAY_MS - 1), None);
    t.text("c1", "half a thought, finished");
    assert_eq!(t.pending_delay(), Some(500));
    t.fire_timer();
    assert_eq!(t.writes, 1);

    let mut restarted = Setup::new(t.disk.clone());
    restarted.scope(Some("a"));
    assert_eq!(
        restarted.get("c1"),
        Some(draft("half a thought, finished", NOW, None))
    );
}

#[test]
fn two_scopes_do_not_see_each_other() {
    let mut t = Setup::new(None);
    let first = draft_scope("host", &id(1));
    let second = draft_scope("host", &id(2));
    assert_ne!(first, second);
    t.scope(Some(&first));
    t.text("c1", "first account");
    t.scope(Some(&second));
    assert_eq!(t.get("c1"), None);
    t.text("c1", "second account");
    t.flush();

    let mut restarted = Setup::new(t.disk.clone());
    restarted.scope(Some(&first));
    assert_eq!(restarted.get("c1").unwrap().text, "first account");
    restarted.scope(Some(&second));
    assert_eq!(restarted.get("c1").unwrap().text, "second account");
}

#[test]
fn blank_text_with_no_reply_removes_the_draft_and_blank_text_with_a_reply_keeps_it() {
    let start = drafts(&[("c1", draft("words", NOW - 10, None))]);
    assert_eq!(put_draft(&start, "c1", "  \n ", None, NOW), Drafts::new());
    assert_eq!(
        put_draft(&start, "c1", "", Some(id(42)), NOW),
        drafts(&[("c1", draft("", NOW, Some(42)))])
    );
}

fn cut_of(text: &str) -> String {
    put_draft(&Drafts::new(), "c1", text, None, NOW)["c1"]
        .text
        .clone()
}

fn pad(n: usize) -> String {
    "x".repeat(n)
}

#[test]
fn text_past_the_length_limit_is_cut() {
    assert_eq!(cut_of(&pad(MAX_DRAFT_CHARS + 500)).len(), MAX_DRAFT_CHARS);
    assert_eq!(cut_of(&pad(MAX_DRAFT_CHARS + 1)).len(), 20_000);
}

#[test]
fn the_cut_never_leaves_half_of_an_astral_character() {
    // Unit 20 000 is the first half of the emoji.
    let text = pad(MAX_DRAFT_CHARS - 1) + "😀 and more";
    assert_eq!(cut_of(&text), pad(MAX_DRAFT_CHARS - 1));
    // An emoji that ends exactly at the limit is kept whole.
    let whole = pad(MAX_DRAFT_CHARS - 2) + "😀 and more";
    assert_eq!(cut_of(&whole), pad(MAX_DRAFT_CHARS - 2) + "😀");
}

#[test]
fn the_cut_never_leaves_part_of_a_mention_token() {
    assert_eq!(
        cut_of(&(pad(MAX_DRAFT_CHARS - 3) + "<@12345> hi")),
        pad(MAX_DRAFT_CHARS - 3)
    );
    assert_eq!(
        cut_of(&(pad(MAX_DRAFT_CHARS - 1) + "<@12345> hi")),
        pad(MAX_DRAFT_CHARS - 1)
    );
    assert_eq!(
        cut_of(&(pad(MAX_DRAFT_CHARS - 4) + " @everyone hi")),
        pad(MAX_DRAFT_CHARS - 4) + " "
    );
    // Text the cut would turn into a standalone @everyone goes too.
    assert_eq!(
        cut_of(&(pad(MAX_DRAFT_CHARS - 10) + " @everyonex")),
        pad(MAX_DRAFT_CHARS - 10) + " "
    );
    assert_eq!(
        cut_of(&(pad(MAX_DRAFT_CHARS - 10) + " @everyone😀")),
        pad(MAX_DRAFT_CHARS - 10) + " "
    );
}

#[test]
fn the_cut_keeps_a_token_that_ends_exactly_at_the_limit_and_typed_text_that_is_no_token() {
    let mention = pad(MAX_DRAFT_CHARS - 8) + "<@12345>";
    assert_eq!(cut_of(&(mention.clone() + " more")), mention);
    let everyone = pad(MAX_DRAFT_CHARS - 10) + " @everyone";
    assert_eq!(cut_of(&(everyone.clone() + " more")), everyone);
    // `<@12` typed as plain text, never a token, is kept as typed.
    let typed = pad(MAX_DRAFT_CHARS - 4) + "<@12";
    assert_eq!(cut_of(&(typed.clone() + " 3")), typed);
}

#[test]
fn text_within_the_limit_is_stored_as_given() {
    for text in ["ends in <@1", "a @everyone", &pad(MAX_DRAFT_CHARS)] {
        assert_eq!(cut_of(text), text);
    }
}

#[test]
fn one_draft_past_the_count_limit_evicts_the_oldest() {
    let mut held = Drafts::new();
    for i in 0..MAX_DRAFTS {
        held = put_draft(&held, &format!("c{i}"), "t", None, NOW + i as u64);
    }
    assert_eq!(held.len(), MAX_DRAFTS);
    held = put_draft(&held, "new", "t", None, NOW + 1000);
    assert_eq!(held.len(), 50);
    assert!(!held.contains_key("c0"));
    assert!(held.contains_key("c1"));
    assert!(held.contains_key("new"));
}

#[test]
fn the_character_total_evicts_the_oldest_first_until_it_fits() {
    let big = "y".repeat(MAX_DRAFT_CHARS);
    let total = |drafts: &Drafts| drafts.values().map(|d| d.text.len()).sum::<usize>();
    let mut held = Drafts::new();
    // Eleven full drafts are 220 000 characters: the oldest goes, ten fit exactly.
    for i in 0..11 {
        held = put_draft(&held, &format!("c{i}"), &big, None, NOW + i);
    }
    assert!(!held.contains_key("c0"));
    assert_eq!(held.len(), 10);
    assert_eq!(total(&held), MAX_SCOPE_CHARS);
    // Two more characters push out the next oldest whole draft.
    let with_small = put_draft(&held, "small", "hi", None, NOW + 20);
    assert!(!with_small.contains_key("c1"));
    assert!(with_small.contains_key("c2"));
    assert!(with_small.contains_key("small"));
    assert_eq!(total(&with_small), 180_002);
}

fn stored_json(scopes: Value) -> String {
    scopes.to_string()
}

fn raw(text: &str, ts: u64) -> Value {
    json!({ "text": text, "replyToId": null, "ts": ts })
}

#[test]
fn a_draft_31_days_old_is_dropped_at_load_and_29_days_old_is_kept() {
    let text = stored_json(json!({
        "a": { "old": raw("old", NOW - 31 * DAY), "recent": raw("recent", NOW - 29 * DAY) }
    }));
    assert_eq!(
        load(&text, NOW),
        file(&[(
            "a",
            drafts(&[("recent", draft("recent", NOW - 29 * DAY, None))])
        )])
    );
    // The age itself still passes, one millisecond more does not.
    let edge = stored_json(json!({ "a": { "c": raw("t", NOW - DRAFT_MAX_AGE_MS) } }));
    assert_eq!(load(&edge, NOW).0.len(), 1);
    assert_eq!(load(&edge, NOW + 1), DraftFile::default());
}

#[test]
fn a_draft_dated_in_the_future_loads_as_now_and_ages_out_from_there() {
    let text = stored_json(json!({
        "a": { "ahead": raw("ahead", NOW + 400 * DAY), "slightly": raw("slightly", NOW + 60_000) }
    }));
    assert_eq!(
        load(&text, NOW),
        file(&[(
            "a",
            drafts(&[
                ("ahead", draft("ahead", NOW, None)),
                ("slightly", draft("slightly", NOW, None))
            ])
        )])
    );
    // Any write keeps the corrected time, so 31 days on the draft is gone.
    let mut t = Setup::new(Some(text.into_bytes()));
    t.scope(Some("b"));
    t.text("c", "t");
    t.flush();
    assert_eq!(t.stored()["a"]["ahead"].saved_at_ms, NOW);
    let later = load_drafts(read(t.disk.as_deref().unwrap()), NOW + 31 * DAY);
    assert_eq!(later, DraftFile::default());
}

#[test]
fn stored_text_past_the_length_limit_is_cut_at_load_the_same_way() {
    let text = stored_json(json!({
        "a": {
            "long": raw(&pad(MAX_DRAFT_CHARS + 500_000), NOW),
            "token": raw(&(pad(MAX_DRAFT_CHARS - 2) + "<@123>"), NOW),
            "astral": raw(&(pad(MAX_DRAFT_CHARS - 1) + "😀"), NOW)
        }
    }));
    let loaded = load(&text, NOW);
    let a = &loaded.0["a"];
    assert_eq!(a["long"].text, pad(MAX_DRAFT_CHARS));
    assert_eq!(a["token"].text, pad(MAX_DRAFT_CHARS - 2));
    assert_eq!(a["astral"].text, pad(MAX_DRAFT_CHARS - 1));
}

const ODD_NAMES: [&str; 3] = ["__proto__", "constructor", "toString"];

#[test]
fn prototype_names_as_scope_ids_load_write_and_read_back() {
    let json = format!(
        r#"{{"__proto__":{{"c1":{{"text":"one","replyToId":null,"ts":{NOW}}}}},"constructor":{{"c1":{{"text":"two","replyToId":null,"ts":{NOW}}}}}}}"#
    );
    let loaded = load(&json, NOW);
    assert_eq!(
        loaded.0.keys().collect::<Vec<_>>(),
        ["__proto__", "constructor"]
    );
    assert_eq!(
        loaded.0["__proto__"],
        drafts(&[("c1", draft("one", NOW, None))])
    );

    let mut t = Setup::new(Some(json.into_bytes()));
    for scope in ODD_NAMES {
        t.scope(Some(scope));
        t.text("c1", &format!("typed in {scope}"));
        t.reply("c1", Some(5));
        assert_eq!(
            t.get("c1"),
            Some(draft(&format!("typed in {scope}"), NOW, Some(5)))
        );
    }
    t.flush();

    let mut restarted = Setup::new(t.disk.clone());
    for scope in ODD_NAMES {
        restarted.scope(Some(scope));
        assert_eq!(
            restarted.get("c1"),
            Some(draft(&format!("typed in {scope}"), NOW, Some(5)))
        );
    }
}

#[test]
fn a_scope_stored_under_proto_does_not_stand_in_for_other_scopes() {
    let json = format!(r#"{{"__proto__":{{"s":{{"text":"t","replyToId":null,"ts":{NOW}}}}}}}"#);
    let mut t = Setup::new(Some(json.into_bytes()));
    t.scope(Some("s"));
    assert_eq!(t.get("c1"), None);
    assert_eq!(t.get("text"), None);
    t.text("c1", "fine");
    t.flush();
    let stored = t.stored();
    assert_eq!(stored.keys().collect::<Vec<_>>(), ["__proto__", "s"]);
    assert_eq!(stored["s"]["c1"].text, "fine");
}

#[test]
fn prototype_names_as_channel_ids_are_ordinary_channels() {
    let json = format!(
        r#"{{"a":{{"__proto__":{{"text":"proto","replyToId":"9","ts":{NOW}}},"constructor":{{"text":"ctor","replyToId":null,"ts":{NOW}}}}}}}"#
    );
    let mut t = Setup::new(Some(json.into_bytes()));
    t.scope(Some("a"));
    assert_eq!(t.get("__proto__"), Some(draft("proto", NOW, Some(9))));
    assert_eq!(t.get("constructor"), Some(draft("ctor", NOW, None)));
    assert_eq!(t.get("toString"), None);
    t.now += 1000;
    t.text("__proto__", "proto, edited");
    assert_eq!(t.get("__proto__").unwrap().reply_to, Some(id(9)));
    t.text("toString", "a new one");
    t.clear("constructor");
    assert_eq!(t.get("constructor"), None);

    let mut restarted = Setup::started_at(t.disk.clone(), NOW + 1000);
    restarted.scope(Some("a"));
    assert_eq!(
        restarted.get("__proto__"),
        Some(draft("proto, edited", NOW + 1000, Some(9)))
    );
    assert_eq!(
        restarted.get("toString"),
        Some(draft("a new one", NOW + 1000, None))
    );
    assert_eq!(restarted.get("constructor"), None);
}

#[test]
fn a_ninth_scope_evicts_the_one_whose_newest_draft_is_oldest() {
    let mut all = serde_json::Map::new();
    for i in 0..MAX_SCOPES as u64 {
        all.insert(
            format!("s{i}"),
            json!({ "c": raw("t", NOW - (i + 1) * DAY), "d": raw("t", NOW - 20 * DAY) }),
        );
    }
    let mut t = Setup::new(Some(Value::Object(all).to_string().into_bytes()));
    t.scope(Some("ninth"));
    t.text("c", "t");
    t.flush();
    let stored = t.stored();
    assert_eq!(stored.len(), 8);
    assert!(stored.contains_key("ninth"));
    // s7's newest draft is 8 days old, the stalest of the eight.
    assert!(!stored.contains_key("s7"));
    assert!(stored.contains_key("s0"));
    // The one pushed out is gone from memory too.
    t.scope(Some("s7"));
    assert_eq!(t.get("c"), None);
}

#[test]
fn broken_json_an_array_and_wrong_shapes_load_as_empty() {
    let empty = DraftFile::default();
    assert_eq!(load("{not json", NOW), empty);
    assert_eq!(load("[1,2]", NOW), empty);
    assert_eq!(load("null", NOW), empty);
    assert_eq!(load("\"text\"", NOW), empty);
    assert_eq!(
        load(&json!({ "a": [raw("t", NOW)] }).to_string(), NOW),
        empty
    );
    assert_eq!(
        load(&json!({ "a": { "c": ["t", null, NOW] } }).to_string(), NOW),
        empty
    );
    let mixed = json!({
        "a": {
            "noText": { "replyToId": null, "ts": NOW },
            "numberText": { "text": 5, "replyToId": null, "ts": NOW },
            "badReply": { "text": "t", "replyToId": {}, "ts": NOW },
            "noTs": { "text": "t", "replyToId": null },
            "stringTs": { "text": "t", "replyToId": null, "ts": "yesterday" },
            "ok": raw("fine", NOW)
        }
    });
    assert_eq!(
        load(&mixed.to_string(), NOW),
        file(&[("a", drafts(&[("ok", draft("fine", NOW, None))]))])
    );
    assert_eq!(
        DraftStore::load(DraftFile::default(), NOW).next_save_ms(),
        None
    );
}

#[test]
fn a_failed_write_loses_nothing_from_memory_and_an_unreadable_file_is_empty() {
    let mut t = Setup::new(None);
    t.disk_full = true;
    t.scope(Some("a"));
    t.text("c1", "kept anyway");
    t.flush();
    assert_eq!(t.writes, 0);
    assert_eq!(t.get("c1").unwrap().text, "kept anyway");
    assert_eq!(read(b"\xff\xfe"), DraftFile::default());
}

#[test]
fn a_null_scope_never_writes_and_keeps_drafts_in_memory_only() {
    let mut t = Setup::new(None);
    t.scope(None);
    t.text("c1", "memory only");
    t.reply("c1", Some(9));
    t.clear("c2");
    assert_eq!(t.store.next_save_ms(), None);
    t.flush();
    t.fire_timer();
    assert_eq!(t.writes, 0);
    assert_eq!(t.get("c1").unwrap().text, "memory only");
    // Choosing a scope starts from what that scope stored, not from memory.
    t.scope(Some("a"));
    assert_eq!(t.get("c1"), None);
    // Leaving it empties memory.
    t.text("c1", "scoped");
    t.scope(None);
    assert_eq!(t.get("c1"), None);
}

#[test]
fn removing_a_channel_draft_leaves_the_others_and_clearing_writes_at_once() {
    let start = drafts(&[
        ("c1", draft("one", NOW, None)),
        ("c2", draft("two", NOW, None)),
    ]);
    assert_eq!(
        remove_draft(&start, "c1"),
        drafts(&[("c2", draft("two", NOW, None))])
    );
    assert_eq!(remove_draft(&start, "missing"), start);

    let mut t = Setup::new(None);
    t.scope(Some("a"));
    t.text("c1", "one");
    t.text("c2", "two");
    t.fire_timer();
    let writes = t.writes;
    t.clear("c1");
    assert_eq!(t.writes, writes + 1);
    assert_eq!(t.stored()["a"].keys().collect::<Vec<_>>(), ["c2"]);
}

#[test]
fn what_is_typed_after_a_clear_does_not_put_off_its_write() {
    let mut t = Setup::new(None);
    t.scope(Some("a"));
    t.text("c1", "one");
    t.fire_timer();
    t.store.clear("c1", t.now);
    t.text("c1", "");
    assert_eq!(t.pending_delay(), Some(0));
}

#[test]
fn a_reply_target_is_kept_with_the_text_and_cleared_on_its_own() {
    let mut t = Setup::new(None);
    t.scope(Some("a"));
    t.text("c1", "about that");
    t.reply("c1", Some(777));
    assert_eq!(t.get("c1"), Some(draft("about that", NOW, Some(777))));
    t.now += 1000;
    t.text("c1", "about that, again");
    assert_eq!(t.get("c1").unwrap().reply_to, Some(id(777)));
    t.reply("c1", None);
    assert_eq!(
        t.get("c1"),
        Some(draft("about that, again", NOW + 1000, None))
    );
    t.text("c1", "");
    assert_eq!(t.get("c1"), None);
}

#[test]
fn a_pending_write_goes_out_when_a_scope_is_left() {
    let mut t = Setup::new(None);
    t.scope(Some("a"));
    t.text("c1", "unsaved");
    t.scope(Some("b"));
    assert_eq!(t.stored()["a"]["c1"].text, "unsaved");
    assert_eq!(t.pending_delay(), None);
}

#[test]
fn inputs_are_not_mutated() {
    let held = drafts(&[("c1", draft("one", NOW - 5, None))]);
    put_draft(&held, "c2", "two", None, NOW);
    put_draft(&held, "c1", "", None, NOW);
    remove_draft(&held, "c1");
    bound_drafts(&held);
    let all = BTreeMap::from([("a".to_owned(), held.clone())]);
    bound_scopes(&all);
    assert_eq!(held, drafts(&[("c1", draft("one", NOW - 5, None))]));
}

#[test]
fn every_start_of_a_written_file_reads_as_nothing_and_the_whole_of_it_as_written() {
    let held = file(&[(
        "1@host",
        drafts(&[("10", draft("héllo 😀 <@2>", NOW, Some(1001)))]),
    )]);
    let bytes = write(&held);
    assert_eq!(read(&bytes), held);
    for end in 0..bytes.len() {
        assert_eq!(read(&bytes[..end]), DraftFile::default(), "{end}");
    }
    let deep = "[".repeat(100_000);
    assert_eq!(read(deep.as_bytes()), DraftFile::default());
}
