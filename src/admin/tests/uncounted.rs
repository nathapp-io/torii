//! A newer command may ask a gateway that is older than it.

use crate::admin::{KeyInfo, ProjectInfo, Uncounted};

/// AC-11: a gateway from before the setting sends none, which is `allow`.
#[test]
fn an_answer_without_the_setting_reads_as_allow() {
    let key = r#"{"id":1,"label":"a","providers":null,"enabled":true,
                  "limits":[],"project":"default"}"#;
    let project = r#"{"id":1,"name":"default","enabled":true,"keys":0,
                      "providers":null,"limits":[]}"#;

    let key: KeyInfo = serde_json::from_str(key).unwrap();
    let project: ProjectInfo = serde_json::from_str(project).unwrap();

    assert_eq!(key.uncounted, Uncounted::Allow);
    assert_eq!(key.stopped_until, None);
    assert_eq!(project.uncounted, Uncounted::Allow);
    assert_eq!(project.stopped_until, None);
}
