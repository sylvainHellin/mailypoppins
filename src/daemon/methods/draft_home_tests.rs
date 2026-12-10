//! `draft.attach` and the attachment list it answers with expand `~` against
//! the test process's sandbox home when they run on a thread with no home
//! override, never against the real home (PERSO-410).

use serde_json::json;

use crate::config::AccountConfig;

#[test]
fn draft_attach_on_another_thread_expands_a_tilde_into_the_sandbox() {
    let (listed, expected) = std::thread::spawn(|| {
        let _data = crate::config::test_env::TestDataDir::new();
        let home = crate::config::test_env::sandbox_home().expect("a sandbox");
        let name = format!("attach-probe-{}.pdf", std::process::id());
        std::fs::create_dir_all(&home).expect("the sandbox");
        std::fs::write(home.join(&name), "probe").expect("the probe");
        let accounts = vec![AccountConfig {
            name: "tum".to_string(),
            default_from: "me@tum.de".to_string(),
            ..Default::default()
        }];
        let drafts = crate::config::drafts_dir("tum");
        std::fs::create_dir_all(&drafts).expect("the drafts dir");
        std::fs::write(
            drafts.join("angebot.md"),
            "---\nid: \"abc123\"\nto: robin@example.org\nsubject: \"Offer\"\nstatus: draft\n---\n\nHallo\n",
        )
        .expect("the draft");
        let listed = super::draft::attach(
            &json!({"account": "tum", "id": "abc123", "path": format!("~/{name}")}),
            &accounts,
        )
        .map_err(|e| e.message);
        let _ = std::fs::remove_file(home.join(&name));
        (listed, home.join(&name))
    })
    .join()
    .expect("the spawned thread");
    let listed = listed.expect("the file in the sandbox is attached");
    let entry = &listed["attachments"][0];
    assert_eq!(entry["path"], json!(expected.display().to_string()));
    assert_eq!(entry["exists"], json!(true));
}
