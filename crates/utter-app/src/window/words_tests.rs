//! The Words page.

use std::sync::mpsc;

use utter_core::words::{self, Entry, Words};

use super::layout::{Piece, Rect, place};
use super::tests::{FakeRuler, facts, tidy};
use super::trial::TrialDaemon;
use super::*;

fn pair(heard: &str, typed: &str) -> Entry {
    Entry {
        heard: heard.into(),
        typed: typed.into(),
    }
}

fn list(pairs: &[(&str, &str)]) -> Words {
    let pairs = pairs.iter().map(|(h, t)| ((*h).into(), (*t).into()));
    Words::new(pairs).expect("a good list")
}

fn with(pairs: &[(&str, &str)], draft: Entry) -> Facts {
    Facts {
        words: Ok(list(pairs)),
        draft,
        ..facts("")
    }
}

fn page(facts: &Facts) -> Page {
    view(facts, Section::Words).page
}

fn form(facts: &Facts) -> NewWord {
    let items = page(facts).items;
    items
        .into_iter()
        .find_map(|item| match item {
            Item::NewWord(new) => Some(new),
            _ => None,
        })
        .expect("a place to enter a pair")
}

fn note(page: &Page) -> Option<(&str, Option<Press>)> {
    page.items.iter().find_map(|item| match item {
        Item::Note {
            text,
            problem: true,
            button,
        } => Some((text.as_str(), button.map(|b| b.press))),
        _ => None,
    })
}

#[test]
fn the_list_is_shown_in_the_files_order() {
    let pairs = [("cube control", "kubectl"), ("engine x", "nginx")];
    let page = page(&with(&pairs, Entry::default()));
    assert_eq!(page.title, "Words (Beta)");
    let shown = page.items.iter().find_map(|item| match item {
        Item::Words(pairs) => Some(pairs.clone()),
        _ => None,
    });
    assert!(
        shown
            == Some(vec![
                pair("cube control", "kubectl"),
                pair("engine x", "nginx")
            ])
    );
}

/// Without any pair there is no empty box, but a word on what the list is for.
#[test]
fn an_empty_list_says_what_it_is_for() {
    let page = page(&with(&[], Entry::default()));
    assert!(!page.items.iter().any(|i| matches!(i, Item::Words(_))));
    assert!(format!("{page:?}").contains("Nothing is on the list yet"));
    assert!(page.items.iter().any(|i| matches!(i, Item::NewWord(_))));
}

#[test]
fn the_hint_follows_what_is_entered() {
    let on_it = [("get", "git")];
    let hint = |heard: &str, typed: &str| {
        let new = form(&with(&on_it, pair(heard, typed)));
        assert_eq!(new.button.press, Press::AddWord);
        (new.button.label, new.button.enabled, new.problem, new.hint)
    };
    let (label, enabled, problem, _) = hint("", "");
    assert_eq!((label, enabled, problem), ("Add", false, false));
    for half in [("cube control", ""), ("", "kubectl"), ("x", "  ")] {
        let (label, enabled, problem, _) = hint(half.0, half.1);
        assert_eq!((label, enabled, problem), ("Add", false, false), "{half:?}");
    }
    assert_eq!(
        hint(" cube control ", "kubectl"),
        (
            "Add",
            true,
            false,
            "Every “cube control” becomes “kubectl”, in every dictation.".into()
        )
    );
    // On the list already, whatever the capitals.
    assert_eq!(
        hint("Get", "GET"),
        (
            "Replace",
            true,
            false,
            "On your list, “get” becomes “git”. Replace makes every “Get” become “GET”.".into()
        )
    );
    assert_eq!(
        hint("get", "git"),
        ("Add", false, false, "This is already on your list.".into())
    );
    let (label, enabled, problem, why) = hint("...", "x");
    assert_eq!((label, enabled, problem), ("Add", false, true));
    assert!(why.contains("at least one letter or digit"), "{why}");
}

/// The words are the user's own: a `*` or a backtick in them is no mark, and what cannot be
/// seen is never shown as if it were fine.
#[test]
fn entered_words_are_shown_as_they_are() {
    let new = form(&with(&[], pair("star", "**bold** `code`")));
    assert!(new.hint.contains("“**bold** `code`”"), "{}", new.hint);
    let placed = place(
        &page(&with(&[], pair("star", "**bold** `code`"))),
        620.0,
        &FakeRuler,
    );
    for (_, piece) in &placed.pieces {
        if let Piece::Text(style, text) = piece
            && text.contains("**bold**")
        {
            assert!(!style.has_marks(), "{style:?}");
        }
    }
    let new = form(&with(&[], pair("a", "b\u{202e}c")));
    assert!(new.problem && !new.hint.contains('\u{202e}'));
}

#[test]
fn a_full_list_takes_no_more_but_can_be_changed() {
    let many: Vec<(String, String)> = (0..words::MAX_ENTRIES)
        .map(|i| (format!("word {i}"), "x".into()))
        .collect();
    let mut f = facts("");
    f.words = Ok(Words::new(many).expect("full"));
    f.draft = pair("one more", "y");
    let new = form(&f);
    assert!(new.problem && !new.button.enabled);
    assert!(new.hint.contains("500 entries"), "{}", new.hint);
    f.draft = pair("word 7", "y");
    assert!(form(&f).button.enabled);
}

/// A mistake in the file is told with its line, and nothing can be changed until then. The
/// settings file has nothing to do with it.
#[test]
fn a_mistake_in_the_file_is_told() {
    let mut f = facts("sounds = maybe");
    assert_eq!(note(&page(&f)), None);
    f.words = Err("line 3: both sides must be in quotes".into());
    let page = page(&f);
    let (text, button) = note(&page).expect("told");
    assert!(
        text.contains("line 3: both sides must be in quotes"),
        "{text}"
    );
    assert_eq!(button, Some(Press::ShowWords));
    assert!(
        !page
            .items
            .iter()
            .any(|i| matches!(i, Item::Words(_) | Item::NewWord(_)))
    );
}

#[test]
fn a_problem_with_the_list_shows_where_words_are_entered() {
    let mut f = with(&[], pair("a", "b"));
    f.problem = Some(Problem {
        key: Some(WORDS.into()),
        text: "no space left".into(),
    });
    let new = form(&f);
    assert!(new.problem && new.hint == "no space left");
    assert!(new.button.enabled, "it can be tried again");
    assert_eq!(note(&page(&f)), None, "not a second time on top");
    f.words = Err("line 1".into());
    let page = page(&f);
    assert!(format!("{page:?}").contains("no space left"), "never lost");
}

/// What is being typed stays when the facts change, until it is on the list.
#[test]
fn what_is_entered_stays_until_it_was_added() {
    let before = with(&[], pair("cube con", ""));
    let mut now = with(&[], Entry::default());
    now.answers = 7;
    now.keep_draft(&before);
    assert!(now.draft == pair("cube con", ""));
    let before = with(&[], pair(" Cube con", "x "));
    let mut now = with(&[("Cube con", "x")], Entry::default());
    now.added = before.added.wrapping_add(1);
    now.keep_draft(&before);
    assert!(now.draft == Entry::default());
    let before = with(&[], pair("cube con", ""));
    // The next pair was begun before the last one was on the list.
    let mut now = with(&[("get", "git")], Entry::default());
    now.added = before.added.wrapping_add(1);
    now.keep_draft(&before);
    assert!(now.draft == pair("cube con", ""));
}

#[test]
fn a_problem_is_over_when_the_user_types_on() {
    let failed = Some(Problem {
        key: Some(WORDS.into()),
        text: "no space left".into(),
    });
    let mut f = with(&[], pair("a", "b"));
    f.problem = failed.clone();
    let told = f.clone();
    f.enter(pair("a", "bc"));
    assert!(f.draft == pair("a", "bc") && f.problem.is_none());
    // The worker still has it, but nothing new went wrong.
    let mut now = told.clone();
    now.keep_draft(&f);
    assert_eq!(now.problem, None);
    now = told.clone();
    now.answers += 1;
    now.keep_draft(&f);
    assert_eq!(now.problem, failed, "it went wrong again");
    // Another problem is not about what is typed here.
    let other = Some(Problem {
        key: None,
        text: "no answer".into(),
    });
    f.problem = other.clone();
    f.enter(pair("a", "bcd"));
    assert_eq!(f.problem, other);
}

#[test]
fn return_goes_to_the_side_that_is_empty() {
    assert_eq!(missing(&pair(" ", "")), Some(Side::Typed));
    assert_eq!(missing(&pair("", "x")), Some(Side::Heard));
    assert_eq!(missing(&pair("", "")), Some(Side::Typed));
    assert_eq!(missing(&pair("x", " ")), Some(Side::Typed));
    assert_eq!(missing(&pair("x", "y")), None);
}

/// utter ends what it types with a full stop, also a single word.
#[test]
fn a_word_said_into_the_field_counts_anywhere_in_a_sentence() {
    let said = pair("Cube control. ", "kubectl");
    let new = form(&with(&[], said.clone()));
    assert!(new.button.enabled && new.hint.contains("“Cube control” becomes"));
    let added = job(Click::AddWord(said.clone()));
    assert_eq!(added, Job::AddWord(pair("Cube control", "kubectl")));
    let on_it = list(&[("Cube control", "kubectl")]);
    assert_eq!(on_it.apply("Run cube control now."), "Run kubectl now.");
    // The fields are empty again once it is on the list.
    let mut now = with(&[("Cube control", "kubectl")], Entry::default());
    now.added += 1;
    now.keep_draft(&with(&[], said));
    assert!(now.draft == Entry::default());
    // Points that belong to the word, and nothing but points.
    for (heard, kept) in [("Node.js", "Node.js"), (".NET", ".NET"), ("...", "...")] {
        assert_eq!(as_said(heard), kept);
    }
}

/// The list is used in the field too, so a word that is on it comes out right there.
#[test]
fn a_word_utter_gets_right_need_not_be_added() {
    let new = form(&with(
        &[("cube control", "kubectl")],
        pair("kubectl.", "kubectl"),
    ));
    assert!(!new.button.enabled && !new.problem);
    assert!(new.hint.contains("right already"), "{}", new.hint);
    // Only capitals differ: that is something to correct.
    assert!(form(&with(&[], pair("Github.", "GitHub"))).button.enabled);
}

#[test]
fn several_ways_to_hear_a_word_are_shown_under_it_once() {
    let pairs = [
        ("cube control", "kubectl"),
        ("engine x", "nginx"),
        ("cube cuttle", "kubectl"),
    ];
    let page = page(&with(&pairs, Entry::default()));
    let placed = place(&page, 620.0, &FakeRuler).pieces;
    let shown: Vec<&str> = placed
        .iter()
        .filter_map(|(_, p)| match p {
            Piece::Text(super::layout::Style::Body, text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        shown,
        [
            "kubectl",
            "cube control",
            "cube cuttle",
            "nginx",
            "engine x"
        ]
    );
}

/// Runs `jobs` beside a word list holding `text`; what was shown, and the list afterwards.
fn served(text: Option<&str>, jobs: Vec<Job>) -> (Vec<Facts>, Option<String>) {
    let dir = tempfile::tempdir().expect("dir");
    let words = dir.path().join("words.toml");
    if let Some(text) = text {
        std::fs::write(&words, text).expect("write");
    }
    let (tx, rx) = mpsc::channel();
    for j in jobs {
        tx.send(j).expect("send");
    }
    drop(tx);
    let mut shown = Vec::new();
    let mut in_finder = Vec::new();
    serve(
        &rx,
        &dir.path().join("config.toml"),
        TrialDaemon::default(),
        &mut |f| in_finder.push(f.to_owned()),
        &mut |f| shown.push(f),
    );
    assert!(in_finder.iter().all(|f| *f == words), "{in_finder:?}");
    (shown, std::fs::read_to_string(&words).ok())
}

#[test]
fn pairs_are_added_replaced_and_removed_in_the_file() {
    let add = |h, t| job(Click::AddWord(pair(h, t)));
    let (shown, text) = served(None, vec![add("cube control", "kubectl")]);
    assert_eq!(text.as_deref(), Some("\"cube control\" = \"kubectl\"\n"));
    let (first, last) = (&shown[0], &shown[1]);
    assert!(first.words == Ok(Words::default()));
    assert!(last.words == Ok(list(&[("cube control", "kubectl")])));
    assert_ne!(first.added, last.added);
    assert_ne!(first.answers, last.answers);

    let mine = "# mine\n\"a\" = \"b\" # why\n\"c\" = \"d\"\n";
    let remove = job(Click::RemoveWord("c".into()));
    let (shown, text) = served(Some(mine), vec![add("A", "z"), remove]);
    assert_eq!(text.as_deref(), Some("# mine\n\"A\" = \"z\" # why\n"));
    assert_eq!(shown[1].problem, None);
}

#[test]
fn a_change_that_did_not_work_is_told_and_changes_nothing() {
    let broken = "\"a\" = \"b\"\nbroken\n";
    for j in [
        Job::AddWord(pair("c", "d")),
        Job::RemoveWord("a".into()),
        Job::ShowWords,
    ] {
        let told = j != Job::ShowWords;
        let (shown, text) = served(Some(broken), vec![j]);
        assert_eq!(text.as_deref(), Some(broken));
        let last = shown.last().expect("facts");
        assert_eq!(last.problem.is_some(), told);
        assert_eq!(last.added, shown[0].added);
        assert!(
            last.words
                .as_ref()
                .is_err_and(|e| e.starts_with("line 2: "))
        );
    }
}

/// The columns of the list and of the two fields are one below the other.
#[test]
fn the_page_is_tidy_with_long_words() {
    let long = "wordafterword ".repeat(4);
    let far = "x".repeat(words::MAX_TYPED);
    let many = with(
        &[("cube control", "kubectl"), (long.trim(), &far)],
        pair("cube control", &far),
    );
    let mut broken = many.clone();
    broken.words = Err("a long story ".repeat(20));
    for f in [&many, &with(&[], Entry::default()), &broken] {
        for width in [560.0, 620.0, 800.0] {
            let placed = place(&page(f), width, &FakeRuler);
            tidy(&placed.pieces, width, placed.height);
        }
    }
    let placed = place(&page(&many), 620.0, &FakeRuler).pieces;
    let of = |want: &dyn Fn(&Piece) -> bool| -> Vec<Rect> {
        let found = placed.iter().filter(|(_, p)| want(p));
        found.map(|(r, _)| *r).collect()
    };
    let text = |t: &'static str| of(&move |p| matches!(p, Piece::Text(_, s) if s == t))[0];
    let field = |side| of(&move |p| matches!(p, Piece::WordField(s, _) if *s == side))[0];
    assert_eq!(text("cube control").x, field(Side::Heard).x);
    assert_eq!(text("kubectl").x, field(Side::Typed).x);
    let removes =
        of(&|p| matches!(p, Piece::Button(b, h) if b.press == Press::RemoveWord && !h.is_empty()));
    assert_eq!(removes.len(), 2);
}
