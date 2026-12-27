// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the callers of a model that serves send, held against its file by a
//! keeper that starts again with nothing in its memory at each point.

use super::*;
use tenir_githost::State;
use tenir_keeper::branch::CLOSED_BY_TENIR;

const TITLE: &str = "Set the shape of growth/answers to what its callers send";
const DAY: i64 = 24;
/// The GPUs that the file lets the model hold, for one version and for two.
const ONE: &str = "nvidia-h100-80gb: 1";
const TWO: &str = "nvidia-h100-80gb: 2";
/// The priorities of the two classes.
const CHAT_IS: i32 = 100;
const BATCH_IS: i32 = -10;

/// Midnight, so many days after the first one on which the model serves a whole
/// day.
fn midnight(days: i64) -> jiff::Timestamp {
    static FIRST: OnceLock<jiff::Timestamp> = OnceLock::new();
    let first = FIRST.get_or_init(|| {
        let day = DAY * 3_600;
        let soon = jiff::Timestamp::now().as_second() + 7_200;
        jiff::Timestamp::from_second((soon / day + 1) * day).unwrap()
    });
    *first + jiff::SignedDuration::from_hours(DAY * days)
}

struct Sending {
    serving: Serving,
    /// Which day of [`midnight`] it is.
    day: i64,
}

impl Sending {
    /// The model serves for two days, and its callers send prompts of `chat`
    /// tokens in the class chat. Those of batch are as the file says.
    async fn new(chat: u32) -> Self {
        let mut sending = Self {
            serving: Serving::new().await,
            day: 2,
        };
        sending.send(chat, 400);
        sending.starts_again();
        sending
    }

    fn send(&mut self, chat: u32, calls: u64) {
        let sends = move |_| vec![(CHAT_IS, chat, calls), (BATCH_IS, 17_000, 200)];
        self.serving.numbers.says().sends = Some(Box::new(sends));
        self.it_is(self.day);
    }

    /// Six in the morning of that day.
    fn it_is(&mut self, day: i64) {
        self.day = day;
        let at = midnight(day) + jiff::SignedDuration::from_hours(6);
        self.serving.numbers.says().clock = Some(at);
    }

    fn starts_again(&mut self) {
        self.serving.world.starts_again();
        self.serving.world.on.has().prometheus = Some(self.serving.server.uri());
    }

    /// Two days later the callers sent that.
    async fn two_days_later(&mut self, chat: u32) {
        self.day += 2;
        self.send(chat, 400);
        self.starts_again();
        self.goes_on().await;
    }

    /// So many ticks that the keeper has looked, and has done what follows.
    async fn goes_on(&self) {
        for _ in 0..15 {
            self.serving.view().await;
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    fn host(&self) -> &LocalHost {
        &self.serving.world.keeper.host
    }

    async fn open(&self) -> Option<ChangeStatus> {
        let mut open = self.serving.world.open().await;
        assert!(open.len() <= 1, "{open:#?}");
        open.pop()
    }

    async fn is_open(&self) -> ChangeStatus {
        self.open().await.expect("a pull request is open")
    }

    fn pull(&self, change: &ChangeStatus) -> Value {
        let path = self.pull_at(change);
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn pull_at(&self, change: &ChangeStatus) -> PathBuf {
        let name = format!("pulls/{}.json", change.change.number);
        self.serving.world.dir.path().join(name)
    }

    /// The team closed it so many days ago.
    fn was_closed(&self, change: &ChangeStatus, days: i64) {
        self.host().close(&change.change).unwrap();
        let ago = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(DAY * days);
        let mut pull = self.pull(change);
        pull["closed_at"] = json!(ago.to_string());
        std::fs::write(self.pull_at(change), pull.to_string()).unwrap();
    }

    /// Alice writes the commit of `change` again, and pushes it in its place.
    fn amends(&self, change: &ChangeStatus, (was, is): (&str, &str)) {
        let dir = TempDir::new().unwrap();
        let (bare, at) = (&self.serving.world.bare, dir.path().join("work"));
        let work = Workdir::clone(bare.to_str().unwrap(), &at, identity("alice")).unwrap();
        work.checkout(&change.change.branch).unwrap();
        let file = self.proposes(change);
        assert!(file.contains(was));
        std::fs::write(at.join(MODEL), file.replace(was, is)).unwrap();
        let by = ["-c", "user.name=alice", "-c", "user.email=alice@acme.test"];
        let amend = ["commit", "-q", "-a", "--amend", "--no-edit"];
        tenir_githost::repo::run(&at, &[&by[..], &amend[..]].concat()).unwrap();
        work.push_replacing(&change.change.branch, &change.head)
            .unwrap();
        let mut pull = self.pull(change);
        pull["pushed"] = json!(["alice"]);
        pull["head"] = json!(work.rev_parse("HEAD").unwrap());
        std::fs::write(self.pull_at(change), pull.to_string()).unwrap();
    }

    /// The file as the head of `change` has it.
    fn proposes(&self, change: &ChangeStatus) -> String {
        let bare = &self.serving.world.bare;
        let file = format!("{}:{MODEL}", change.head.0);
        tenir_githost::repo::run(bare, &["show", &file]).unwrap()
    }

    async fn file(&self) -> String {
        let files = self.serving.world.main().await.files;
        String::from_utf8(files[MODEL].clone()).unwrap()
    }

    async fn team_writes(&self, was: &str, is: &str) {
        let file = self.file().await;
        assert!(file.contains(was));
        let file = file.replace(was, is);
        self.serving.world.commit(&text(MODEL, file), "Our own");
    }

    /// The model runs on one copy, so that its share has room for another
    /// version, and its file asks for one.
    async fn asks_for_another(&self) {
        let world = &self.serving.world;
        let mut record = world.main().await;
        let mut platform = record.platforms.remove(&lab()).unwrap();
        platform.models[0].versions[0].replicas = 1;
        let files = platform_files(&record, &lab(), &packs(), &platform).unwrap();
        world.commit(&files, "One copy");
        let other = SHOP.replace(SHOP.rsplit(':').next().unwrap(), &"1".repeat(40));
        let file = self.file().await;
        assert!(file.contains(SHOP) && file.contains(ONE));
        let next = file.replace(SHOP, &other).replace(ONE, TWO);
        world.commit(&text(MODEL, next), "Another version");
    }

    /// Why Tenir closed it, in the last thing said there.
    async fn why_closed(&self, change: &ChangeStatus) -> String {
        let now = self.host().change(&change.change).await.unwrap();
        assert_eq!(now.state, State::Closed);
        let said = self.host().comments(&change.change).await.unwrap();
        let last = said.last().expect("it says why").body.clone();
        let why = last.strip_prefix(CLOSED_BY_TENIR).expect("Tenir's mark");
        why.trim_start_matches(": ").to_owned()
    }
}

/// One pull request asks the team, on its file alone. The keeper repeats
/// nothing as it starts again, and merges it once a member approves. The model
/// that serves goes on as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_shape_that_callers_do_not_send_is_proposed_once() {
    let mut sending = Sending::new(9_100).await;
    let before = sending.file().await;
    let serves = sending.serving.world.placed("answers").await;
    let started = sending.serving.world.on.started();
    sending.goes_on().await;

    let open = sending.is_open().await;
    assert_eq!(open.title, TITLE);
    assert_eq!(open.author, "tenir[bot]");
    assert_eq!(open.paths, [MODEL]);
    let proposed = sending.proposes(&open);
    let written = proposed.lines().zip(before.lines());
    let written: Vec<_> = written.filter(|(is, was)| is != was).collect();
    let [(is, was)] = written[..] else {
        panic!("one line changes: {written:?}")
    };
    assert!(was.contains("{ prompt: 2000, sharedPrefix: 1500, output: 300 }"));
    // By bytes alone it is known within two edges, of which that is the nearer.
    let known = "{ prompt: 8100, sharedPrefix: 1500, output: 300 }";
    assert!(is.contains(known), "{is}");
    // Nobody is named, and nothing that was sent.
    let body = sending.pull(&open)["body"].as_str().unwrap().to_owned();
    assert!(body.contains("`chat`, 800 calls"), "{body}");
    assert!(!body.contains("helpdesk"), "{body}");

    // The card says it, and the status does not.
    let view = sending.serving.looks().await;
    assert_eq!(view.state, WorkloadState::Kept);
    assert!(!view.because.contains('#'), "{}", view.because);
    sending.goes_on().await;
    let view = sending.serving.view().await;
    let line = view.card.iter().find(|l| l.label == "what callers send");
    let line = &line.expect("a line about it").value;
    assert!(
        line.starts_with("half of the prompts of chat have at most 8,100 to "),
        "{line}"
    );
    assert!(!line.contains("batch"), "{line}");

    // The gate asks for a member of the team, and nobody else will do.
    let same = sending.is_open().await;
    assert_eq!(
        (same.change.number, &same.head),
        (open.change.number, &open.head)
    );
    let Gate::Failed { summary } = &same.gate else {
        panic!("{:?}", same.gate)
    };
    assert!(summary.contains("approval from team growth"), "{summary}");
    sending.host().approve(&open.change, "alice").unwrap();
    sending.goes_on().await;
    let merged = sending.host().change(&open.change).await.unwrap();
    assert_eq!(merged.state, State::Merged);
    assert_eq!(sending.file().await, proposed);

    // It serves on, is kept, and is neither placed nor proven again: a shape
    // alone has no other version tried beside it.
    let mut later = Vec::new();
    for _ in 0..2 {
        sending.two_days_later(9_100).await;
        assert_eq!(sending.open().await, None);
        later.push(sending.serving.view().await);
    }
    assert_eq!(sending.serving.world.placed("answers").await, serves);
    assert_eq!(sending.serving.world.on.started(), started);
    for view in later {
        assert_eq!(view.state, WorkloadState::Kept, "{}", view.because);
        assert!(view.card.iter().all(|l| l.label != "what callers send"));
    }
}

/// It is made again as the callers move on, stays as main does, and closes with
/// one sentence when they come back.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_one_follows_what_callers_send() {
    let mut sending = Sending::new(9_100).await;
    sending.goes_on().await;
    let first = sending.is_open().await;

    // A little more changes nothing.
    sending.two_days_later(9_900).await;
    assert_eq!(sending.is_open().await.head, first.head);
    // Another change of the file goes in beside it, and it follows on main.
    sending
        .team_writes("kind: Workload", "# Ours\nkind: Workload")
        .await;
    sending.starts_again();
    sending.goes_on().await;
    let beside = sending.is_open().await;
    assert_eq!(beside.change.number, first.change.number);

    sending.two_days_later(26_000).await;
    let again = sending.is_open().await;
    assert_eq!(again.change.number, first.change.number);
    assert_ne!(sending.proposes(&again), sending.proposes(&first));
    assert!(sending.proposes(&again).starts_with("# Ours\n"));

    sending.two_days_later(2_000).await;
    assert_eq!(sending.open().await, None);
    let why = sending.why_closed(&first).await;
    assert!(why.ends_with(" no longer asks for this change."), "{why}");
    assert_eq!(why.matches(". ").count(), 0, "one sentence: {why}");

    // It does not open one again each time that they come and go.
    sending.two_days_later(26_000).await;
    assert_eq!(sending.open().await, None);
}

/// A team that closes it is left alone for 30 days, or until the numbers move.
#[tokio::test(flavor = "multi_thread")]
async fn a_team_that_closed_it_is_not_asked_again_for_a_while() {
    let mut sending = Sending::new(7_000).await;
    sending.goes_on().await;
    let first = sending.is_open().await;
    sending.was_closed(&first, 29);
    sending.goes_on().await;
    sending.two_days_later(7_200).await;
    assert_eq!(sending.open().await, None);

    // They moved as far again.
    sending.two_days_later(26_000).await;
    let moved = sending.is_open().await;
    assert_ne!(moved.change.number, first.change.number);

    // They come back to what the team declined: that one closes, and nothing
    // asks for either again.
    sending.two_days_later(7_000).await;
    let why = sending.why_closed(&moved).await;
    assert!(why.ends_with(" no longer asks for this change."), "{why}");
    for sent in [7_000, 26_000] {
        sending.two_days_later(sent).await;
        assert_eq!(sending.open().await, None);
    }

    // The days are over.
    sending.was_closed(&moved, 31);
    sending.two_days_later(26_000).await;
    let last = sending.is_open().await;
    assert_ne!(last.change.number, moved.change.number);
}

/// What the team writes itself wins: on main, and into the pull request.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_team_writes_itself_stays() {
    let mut sending = Sending::new(9_100).await;
    sending.goes_on().await;
    let first = sending.is_open().await;
    let theirs = sending
        .proposes(&first)
        .replace("output: 300", "output: 400");
    let files = text(MODEL, theirs.clone());
    sending
        .host()
        .push_to_change_as(&first.change, files, "alice")
        .unwrap();
    for sent in [26_000, 2_000] {
        sending.two_days_later(sent).await;
        assert_eq!(sending.proposes(&sending.is_open().await), theirs);
    }
    // Main moves on, and what they pushed beside the shape goes in with it.
    sending
        .team_writes("kind: Workload", "# Ours\nkind: Workload")
        .await;
    let another = "workloads/growth/replies/workload.yaml";
    let more = text(another, model("replies", CHAT));
    sending
        .host()
        .push_to_change_as(&first.change, more, "alice")
        .unwrap();
    sending.host().approve(&first.change, "bob").unwrap();
    sending.starts_again();
    sending.goes_on().await;
    let merged = sending.host().change(&first.change).await.unwrap();
    assert_eq!(merged.state, State::Merged, "{merged:#?}");
    assert!(sending.file().await.contains("output: 400"));
}

/// One commit is somebody's own too, when they wrote Tenir's again.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_that_a_person_amended_stays() {
    let mut sending = Sending::new(9_100).await;
    sending.goes_on().await;
    let first = sending.is_open().await;
    sending.amends(&first, ("output: 300", "output: 400"));
    let theirs = sending.is_open().await;
    assert_ne!(theirs.head, first.head);
    for sent in [26_000, 2_000] {
        sending.two_days_later(sent).await;
        assert_eq!(sending.is_open().await.head, theirs.head);
    }
}

/// A shape that the team writes on main is its answer about that class, and
/// about no other.
#[tokio::test(flavor = "multi_thread")]
async fn a_shape_that_the_team_writes_is_its_answer() {
    let mut sending = Sending::new(9_100).await;
    sending.goes_on().await;
    let first = sending.is_open().await;
    sending
        .team_writes("prompt: 4000-30000", "prompt: 4000-29000")
        .await;
    sending.starts_again();
    sending.goes_on().await;
    assert_eq!(sending.is_open().await.change, first.change);

    sending.team_writes("prompt: 2000,", "prompt: 4000,").await;
    sending.starts_again();
    sending.goes_on().await;
    let why = sending.why_closed(&first).await;
    let said = "growth has changed the shape of `chat` in the file itself.";
    assert_eq!(why, said);
    // It is still off, and the team has decided.
    sending.two_days_later(9_100).await;
    assert_eq!(sending.open().await, None);
    assert!(sending.file().await.contains("prompt: 4000,"));
}

/// While another version is tried beside the one that serves, nothing is
/// proposed: which of the two the numbers are of would be a guess.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_with_two_versions_is_asked_nothing() {
    let mut sending = Sending::new(9_100).await;
    let before = sending.file().await;
    let serves = sending.serving.world.placed("answers").await.unwrap();
    // Its server alone is there, so another one does not come up.
    let serves = format!("answers-{}", serves.versions[0].id);
    let on = &sending.serving.world.on;
    on.has().applied = Some(vec![serves]);
    on.has().fetches = Some(Vec::new());
    sending.asks_for_another().await;
    sending.goes_on().await;
    let says = sending.serving.view().await.because;
    let placed = sending.serving.world.placed("answers").await.unwrap();
    assert_eq!(placed.versions.len(), 2, "{says}");
    sending.two_days_later(9_100).await;
    let placed = sending.serving.world.placed("answers").await.unwrap();
    assert_eq!(placed.versions.len(), 2);
    assert_eq!(sending.open().await, None);

    // The team gives that version up, and the same calls ask for the shape.
    let world = &sending.serving.world;
    world.commit(&text(MODEL, before), "The one that serves");
    sending.two_days_later(9_100).await;
    let placed = sending.serving.world.placed("answers").await.unwrap();
    assert_eq!(placed.versions.len(), 1);
    assert_eq!(sending.is_open().await.title, TITLE);
}

/// An approved shape waits while the file asks for another version, since that
/// one would be tried again for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_approved_shape_waits_for_another_version() {
    let sending = Sending::new(9_100).await;
    sending.goes_on().await;
    let open = sending.is_open().await;
    let before = sending.file().await;
    // The last server of that version never goes, so it is not placed.
    sending.asks_for_another().await;
    sending.goes_on().await;
    sending.host().approve(&open.change, "alice").unwrap();
    sending.goes_on().await;
    let waits = sending.is_open().await;
    assert_eq!(waits.change, open.change);
    assert_eq!(waits.gate, Gate::Passed);

    let world = &sending.serving.world;
    world.commit(&text(MODEL, before), "The one that serves");
    sending.goes_on().await;
    let merged = sending.host().change(&open.change).await.unwrap();
    assert_eq!(merged.state, State::Merged, "{merged:#?}");
}

/// Nothing is proposed on what cannot be told, and nothing about a model that
/// is not kept, is being changed or has gone.
#[tokio::test(flavor = "multi_thread")]
async fn there_is_a_time_to_say_nothing() {
    // Late in the evening `midnight` begins a day after the first whole one, so
    // as not to miss it. That is told before the model serves: where midnight
    // passes meanwhile, it has no whole day yet.
    let late = midnight(0) - jiff::SignedDuration::from_hours(DAY) > jiff::Timestamp::now();
    let mut sending = Sending::new(9_100).await;
    // One whole day, and 99 calls.
    sending.it_is(if late { 0 } else { 1 });
    sending.starts_again();
    sending.goes_on().await;
    assert_eq!(sending.open().await, None);
    sending.day = 2;
    sending.send(9_100, 99);
    sending.starts_again();
    sending.goes_on().await;
    assert_eq!(sending.open().await, None);

    // Prometheus is away.
    sending.send(9_100, 400);
    sending.serving.numbers.says().silent = true;
    sending.starts_again();
    sending.goes_on().await;
    assert_eq!(sending.open().await, None);
    sending.serving.numbers.says().silent = false;

    // The promise is missed, though in one hour alone.
    let now = midnight(2) + jiff::SignedDuration::from_hours(6);
    let hours = |n| now - jiff::SignedDuration::from_hours(n);
    sending.serving.numbers.says().slow = vec![(hours(1), hours(-1))];
    sending.starts_again();
    sending.goes_on().await;
    assert_eq!(sending.open().await, None);
    sending.serving.numbers.says().slow = Vec::new();

    // Somebody is changing the file.
    let file = sending
        .file()
        .await
        .replace("kind: Workload", "# Ours\nkind: Workload");
    let ours = tenir_githost::NewChange {
        branch: "ours".into(),
        title: "Ours".into(),
        body: String::new(),
        files: text(MODEL, file),
    };
    let ours = sending.host().open_change_as(ours, "alice").unwrap();
    sending.starts_again();
    sending.goes_on().await;
    assert_eq!(sending.is_open().await.change, ours);
    sending.host().close(&ours).unwrap();

    // It is retired while one is open.
    sending.starts_again();
    sending.goes_on().await;
    let open = sending.is_open().await;
    let gone = Files::from([(MODEL.to_owned(), None)]);
    sending.serving.world.commit(&gone, "Retire it");
    for _ in 0..10 {
        sending.serving.world.keeper.tick().await;
    }
    let why = sending.why_closed(&open).await;
    assert_eq!(
        why,
        "growth/answers is not accepted any more, or does not serve."
    );
}
