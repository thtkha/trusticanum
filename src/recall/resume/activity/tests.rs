use super::*;
use crate::recall::Link;
use serde_json::json;

fn entry(at: i64, kind: &str, name: &str) -> TimelineEntry {
    serde_json::from_value(json!({
        "key":format!("event:{name}"),"kind":kind,"title":name,
        "source": if kind == "command" { "run" } else { "claude" },
        "timestamp_ms":at, "time_basis":"observed", "observed_at_ms": at,
        "project_title":"gateway","project_id":"gateway","excerpt":name,
        "location":"exit 0 · session test","device_id":"device","session_id":"test",
    }))
    .unwrap()
}

#[test]
fn co_timed_reply_after_prompt_in_key_order_still_belongs_to_turn() -> Result<()> {
    for legacy in [true, false] {
        let mut events = [
            entry(3, "reply", "different-turn"),
            entry(2, "prompt", "z"),
            entry(2, "reply", "y"),
            entry(2, "reply", "x"),
        ];
        events[2].device_id = Some("different".into());
        if !legacy {
            for event in &mut events[1..] {
                event.turn_id = Some("turn".into());
            }
            events[0].turn_id = Some("other".into());
        }
        let mut read = |q: &Request| {
            assert!(legacy);
            assert!(matches!(q, Request::Read {key,..} if key=="event:z"));
            Ok(Response::Evidence {
                hit: Box::new(events[1].hit.clone()),
                text: "".into(),
                offset: 0,
                next_offset: None,
                related: events[2..]
                    .iter()
                    .map(|event| Link {
                        key: event.hit.key.clone(),
                        relation: "same turn".into(),
                        title: "".into(),
                    })
                    .collect(),
            })
        };
        let turn = exchange(&mut read, "gateway", &events)?.unwrap();
        assert_eq!(turn.reply.unwrap().key, "event:x");
        assert!(
            exchange(&mut read, "gateway", &events[..3])?
                .unwrap()
                .reply
                .is_none()
        );
    }
    Ok(())
}

#[test]
fn hidden_failure_cannot_absorb_the_most_recent_success() -> Result<()> {
    let events = (0..=5)
        .rev()
        .map(|at| {
            let mut row = entry(at, "command", &at.to_string());
            row.observation = Some(Observation {
                result: Outcome::Exit(if at == 5 { 0 } else { 1 }),
                argv_sha256: Some(format!("{:064x}", at % 5)),
                lookup: false,
            });
            row
        })
        .collect();
    let rows = select(events, &mut Coverage::default())?;
    assert_eq!(rows.len(), PAGE);
    assert_eq!(rows.last().unwrap().key, "event:5");
    assert!(rows[..PAGE - 1].iter().all(|a| a.failed));
    Ok(())
}

#[test]
fn clipped_legacy_argv_can_identify_a_lookup_but_not_prove_a_repeat() {
    let mut event = entry(1, "command", "old");
    let argv = serde_json::to_string(&["trusticanum", "recall", "read", &"f".repeat(900)]).unwrap();
    event.hit.title = clip(&argv, 160);
    event.hit.excerpt = clip(&format!("argv: {argv}"), 350);
    let observed = Observation::legacy(&event).unwrap();
    assert!(observed.lookup);
    assert!(observed.argv_sha256.is_none());

    event.hit.excerpt = format!("argv: {argv}");
    event.hit.location = "exit 1 · redacted · session test".into();
    let masked = Observation::legacy(&event).unwrap();
    assert!(!masked.lookup);
    assert!(masked.argv_sha256.is_none());
    event.hit.location = "session test".into();
    event.hit.excerpt = "exit 0 · session test".into();
    assert!(Observation::legacy(&event).is_none());
}
