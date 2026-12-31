use super::*;
use crate::{
    thread_rag::{ThreadRagQuery, search_projected, search_records},
    thread_rank::Inputs,
    threads::{DelegateRun, ThreadRecord},
};

#[test]
fn thread_rag_scoped_projection_matches_live_messages_delegates_and_ties() {
    let thread = |id: &str, project: &str| -> ThreadRecord {
        serde_json::from_value(json!({
            "id":id,"title":"","provider":"local","model":"local","created_at":"1","updated_at":"1",
            "project_id":project,"messages":[
                {"id":"b","created_at":"2","content":"alpha beta","role":"user"},
                {"id":"a","created_at":"2","content":"alpha beta","role":"user"},
                {"id":"z","created_at":"3","content":"gamma","role":"assistant"}
            ]
        }))
        .unwrap()
    };
    let delegate = |id: &str| -> DelegateRun {
        serde_json::from_value(json!({
            "id":id,"parent_thread_id":"t","provider":"","model":"","summary":"alpha beta",
            "state":"completed","updated_at":"2"
        }))
        .unwrap()
    };
    let threads = [thread("t", "ok"), thread("u", "excluded")];
    let delegates = [delegate("second"), delegate("first")];
    for (role, limit, expected, corpus) in [
        (
            None,
            10,
            vec!["d-000003", "d-000004", "d-000002", "d-000001"],
            5,
        ),
        (None, 1, vec!["d-000003"], 5),
        (Some("user"), 10, vec!["d-000002", "d-000001"], 2),
        (Some("assistant"), 10, vec![], 1),
        (Some("delegate"), 10, vec!["d-000001", "d-000002"], 2),
    ] {
        let req = ThreadRagQuery {
            source: None,
            query: "alpha beta".into(),
            project_id: Some("ok".into()),
            thread_id: None,
            role: role.map(String::from),
            include_delegates: None,
            limit: Some(limit),
        };
        let live = search_records(&threads, &delegates, &req).unwrap();
        let mut projected = None;
        search_projected(&threads, &delegates, &req, |i| projected = Some(i.clone())).unwrap();
        let input = projected.unwrap();
        rank::inputs(&input).unwrap();
        assert_eq!(input.doc_count, corpus);
        let raw = String::from_utf8(encode(&input).unwrap()).unwrap();
        assert!(!raw.contains("alpha") && !raw.contains("second"));
        let replay = rank::run(
            &input,
            &Params {
                search_limit: limit,
                ..Default::default()
            },
        );
        assert_eq!(replay.hits, expected);
        let ids = live
            .hits
            .iter()
            .map(|h| {
                h.message_id
                    .as_ref()
                    .or(h.delegate_id.as_ref())
                    .unwrap()
                    .as_str()
            })
            .collect::<Vec<_>>();
        let mapping = if role == Some("delegate") {
            vec!["second", "first"]
        } else {
            vec!["b", "a", "second", "first"]
        };
        let replay_ids = replay
            .hits
            .iter()
            .map(|r| mapping[r[2..].parse::<usize>().unwrap() - 1])
            .collect::<Vec<_>>();
        assert_eq!(ids, replay_ids);
        if role.is_none() {
            assert_eq!(live.total_matches, 4);
        }
    }
}

#[test]
fn each_knob_changes_a_decision() {
    let mut input: Inputs = serde_json::from_value(vector()["inputs"].clone()).unwrap();
    let hits = |i: &Inputs, p: Params| rank::run(i, &p).hits;
    let defaults = Params::default();
    assert_eq!(
        hits(
            &input,
            Params {
                search_limit: 1,
                ..defaults
            }
        ),
        ["d-000001"]
    );
    input.docs[1].title_hit[0] = true;
    assert_ne!(
        hits(&input, defaults.clone()),
        hits(
            &input,
            Params {
                title_match_boost: 10.0,
                ..defaults
            }
        )
    );
    input.docs[1].title_hit[0] = false;
    input.docs[0].trigram_overlap = 0;
    assert_ne!(
        hits(&input, defaults.clone()),
        hits(
            &input,
            Params {
                trigram_bonus_weight: 0.0,
                ..defaults
            }
        )
    );
    input.docs[0].trigram_overlap = 1;
    input.df.push(2);
    for doc in &mut input.docs {
        doc.tf.push(1);
        doc.title_hit.push(false);
    }
    input.docs[1].phrase_hit = true;
    assert_ne!(
        hits(&input, defaults.clone()),
        hits(
            &input,
            Params {
                exact_phrase_bonus: 0.0,
                ..defaults
            }
        )
    );
    input.docs[1].phrase_hit = false;
    input.df.extend([0, 0, 0]);
    for doc in &mut input.docs {
        doc.tf.extend([0, 0, 0]);
        doc.title_hit.extend([false; 3]);
    }
    rank::inputs(&input).unwrap();
    assert!(hits(&input, defaults.clone()).is_empty());
    assert_eq!(
        hits(
            &input,
            Params {
                min_multi_term_coverage_ratio: 0.4,
                ..defaults
            }
        )
        .len(),
        2
    );
}

#[test]
fn frequency_suppression_strong_match_and_rounded_score() {
    let mut input: Inputs = serde_json::from_value(vector()["inputs"].clone()).unwrap();
    let p = Params::default();
    let ranking = crate::thread_rank::rank(&input, &p);
    assert_eq!(ranking.hits, [(0, 2.203), (1, 1.943)]);
    input.doc_count = 5;
    input.total_doc_len = 20;
    for i in 2..4 {
        let mut doc = input.docs[0].clone();
        doc.tie_order = i;
        doc.alias = format!("d-{:06}", i + 1);
        input.docs.push(doc);
    }
    input.df[0] = 4;
    assert!(rank::run(&input, &p).hits.is_empty());
    input.doc_count = 100;
    input.total_doc_len = 400;
    input.df = vec![4, 4, 4, 0, 0, 0, 0];
    for d in &mut input.docs {
        d.tf = vec![1, 1, 1, 0, 0, 0, 0];
        d.title_hit = vec![false; 7];
    }
    assert_eq!(rank::run(&input, &p).hits.len(), 4);
}
