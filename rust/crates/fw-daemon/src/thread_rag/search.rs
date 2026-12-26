fn is_substantive_token(token: &str) -> bool {
    if token.chars().count() < MIN_SUBSTANTIVE_TERM_CHARS || is_rag_stopword(token) {
        return false;
    }
    if token.contains('_') || token.contains('-') {
        return token
            .split(['_', '-'])
            .any(|part| part.chars().count() >= MIN_SUBSTANTIVE_TERM_CHARS && !is_rag_stopword(part));
    }
    true
}

/// Extracts deduplicated, substantive lowercase query terms from `query`,
/// stripping [`RAG_QUERY_STOPWORDS`] and tokens shorter than [`MIN_SUBSTANTIVE_TERM_CHARS`].
#[must_use]
pub fn extract_substantive_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    for token in tokenize(query) {
        if is_substantive_token(&token) && seen.insert(token.clone()) {
            terms.push(token);
        }
    }
    terms
}

/// Builds a stack-keyed lookup table (`[char; 3]` -> dense index) of unique non-whitespace
/// character trigrams in `text` without allocating a `String` per trigram.
fn build_query_trigram_index(text: &str) -> HashMap<[char; TRIGRAM_WINDOW_LEN], usize> {
    let mut index = HashMap::new();
    let mut window = ['\0'; TRIGRAM_WINDOW_LEN];
    let mut filled = 0_usize;
    for ch in text.chars().take(MAX_TRIGRAM_CHARS) {
        if filled < TRIGRAM_WINDOW_LEN {
            window[filled] = ch;
            filled += 1;
            if filled < TRIGRAM_WINDOW_LEN {
                continue;
            }
        } else {
            window[0] = window[1];
            window[1] = window[2];
            window[2] = ch;
        }
        if !window[0].is_whitespace() && !window[1].is_whitespace() && !window[2].is_whitespace() {
            let next_id = index.len();
            index.entry(window).or_insert(next_id);
        }
    }
    index
}

/// Streams `[char; 3]` windows over the leading [`MAX_TRIGRAM_CHARS`] characters of `lower_text`
/// and counts the overlap against `query_trigrams` without allocating per-document sets.
fn trigram_overlap(
    lower_text: &str,
    query_trigrams: &HashMap<[char; TRIGRAM_WINDOW_LEN], usize>,
    seen_query_trigrams: &mut [bool],
) -> usize {
    if query_trigrams.is_empty() {
        return 0;
    }
    seen_query_trigrams.fill(false);
    let target = query_trigrams.len();
    let mut overlap = 0_usize;
    let mut window = ['\0'; TRIGRAM_WINDOW_LEN];
    let mut filled = 0_usize;
    for ch in lower_text.chars().take(MAX_TRIGRAM_CHARS) {
        if filled < TRIGRAM_WINDOW_LEN {
            window[filled] = ch;
            filled += 1;
            if filled < TRIGRAM_WINDOW_LEN {
                continue;
            }
        } else {
            window[0] = window[1];
            window[1] = window[2];
            window[2] = ch;
        }
        if !window[0].is_whitespace()
            && !window[1].is_whitespace()
            && !window[2].is_whitespace()
            && let Some(&id) = query_trigrams.get(&window)
            && !seen_query_trigrams[id]
        {
            seen_query_trigrams[id] = true;
            overlap += 1;
            if overlap == target {
                break;
            }
        }
    }
    overlap
}

fn extract_snippet(scrubbed: &str, matched_terms: &[String]) -> String {
    let collapsed: String = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    let total_chars = collapsed.chars().count();
    if total_chars <= MAX_SNIPPET_CHARS {
        return collapsed;
    }
    let lower = collapsed.to_lowercase();
    let match_byte = matched_terms
        .iter()
        .filter_map(|t| lower.find(t.as_str()))
        .min()
        .unwrap_or(0);
    let match_char = lower[..match_byte].chars().count();
    let half = MAX_SNIPPET_CHARS / 3;
    let start_char = match_char.saturating_sub(half);
    let end_char = (start_char + MAX_SNIPPET_CHARS).min(total_chars);
    let snippet: String = collapsed
        .chars()
        .skip(start_char)
        .take(end_char - start_char)
        .collect();
    match (start_char > 0, end_char < total_chars) {
        (true, true) => format!("...{snippet}..."),
        (true, false) => format!("...{snippet}"),
        (false, true) => format!("{snippet}..."),
        (false, false) => snippet,
    }
}

/// Runs hybrid BM25 + exact-phrase + trigram search over the supplied threads and delegates.
pub fn search_records(
    threads: &[ThreadRecord],
    delegates: &[DelegateRun],
    req: &ThreadRagQuery,
) -> Result<ThreadRagSearchResult, &'static str> {
    search_projected(threads, delegates, req, |_| {})
}

pub(crate) fn search_projected(
    threads: &[ThreadRecord],
    delegates: &[DelegateRun],
    req: &ThreadRagQuery,
    inspect: impl FnOnce(&Inputs),
) -> Result<ThreadRagSearchResult, &'static str> {
    let trimmed_query = req.query.trim();
    if trimmed_query.is_empty() || trimmed_query.len() > MAX_QUERY_BYTES {
        return Err("invalid_query");
    }
    let limit = req
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let include_delegates = req.include_delegates.unwrap_or(true);
    let project_filter = req.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let thread_filter = req.thread_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let role_filter = req.role.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let query_lower = trimmed_query.to_lowercase();
    let query_tokens_vec = tokenize(trimmed_query);
    if query_tokens_vec.is_empty() {
        return Err("invalid_query");
    }
    let query_terms = extract_substantive_terms(trimmed_query);
    if query_terms.is_empty() {
        return Ok(ThreadRagSearchResult {
            schema_version: SCHEMA_VERSION,
            ok: true,
            query: scrub_for_export(trimmed_query, None),
            indexed_threads: 0,
            indexed_messages: 0,
            indexed_delegates: 0,
            total_matches: 0,
            hits: Vec::new(),
        });
    }
    let substantive_query = query_terms.join(" ");
    let query_trigrams = build_query_trigram_index(&substantive_query);
    let total_query_terms = query_terms.len();
    let query_term_idx: HashMap<&str, usize> = query_terms
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_str(), i))
        .collect();

    let mut thread_meta: HashMap<&str, ThreadIndexEntry<'_>> =
        HashMap::with_capacity(threads.len());
    let mut candidates: Vec<CandidateDoc<'_>> = Vec::new();
    let mut df = vec![0_usize; total_query_terms];
    let mut tok_buf = String::with_capacity(64);
    let mut scratch_counts = vec![0_usize; total_query_terms];
    let mut indexed_threads = 0_usize;
    let mut indexed_messages = 0_usize;
    let mut indexed_delegates = 0_usize;
    let mut total_docs = 0_usize;
    let mut total_doc_len = 0_usize;

    for thread in threads {
        if let Some(pid) = project_filter
            && thread.project_id.as_deref() != Some(pid)
        {
            continue;
        }
        if let Some(tid) = thread_filter
            && thread.id != tid
        {
            continue;
        }
        indexed_threads += 1;
        let scrubbed_title = scrub_for_export_cow(&thread.title, None);
        let mut title_doc_len = 0_usize;
        let mut title_term_counts = vec![0_usize; total_query_terms];
        for_each_token(&scrubbed_title, &mut tok_buf, |tok| {
            title_doc_len += 1;
            if let Some(&idx) = query_term_idx.get(tok) {
                title_term_counts[idx] += 1;
            }
        });

        // Automatic clears retain the transcript for display. Retrieval must not
        // re-inject pre-clear history or an unverified snapshot into a new prompt.
        let Ok((history, _)) = thread.verified_history() else { continue };
        for msg in history {
            if crate::dynamic_rag::cancel::cancelled() {
                return Err("cancelled");
            }
            if let Some(rf) = role_filter
                && !msg.role.eq_ignore_ascii_case(rf)
            {
                continue;
            }
            indexed_messages += 1;
            let scrubbed = scrub_for_export_cow(&msg.content, None);
            let mut doc_len = title_doc_len;
            scratch_counts.copy_from_slice(&title_term_counts);
            for_each_token(&scrubbed, &mut tok_buf, |tok| {
                doc_len += 1;
                if let Some(&idx) = query_term_idx.get(tok) {
                    scratch_counts[idx] += 1;
                }
            });
            let effective_doc_len = doc_len.max(1);
            total_docs += 1;
            total_doc_len += effective_doc_len;

            let mut matched_any = false;
            for (idx, &count) in scratch_counts.iter().enumerate() {
                if count > 0 {
                    df[idx] += 1;
                    matched_any = true;
                }
            }
            if matched_any {
                candidates.push(CandidateDoc {
                    kind: "message",
                    thread_id: thread.id.as_str(),
                    message_id: Some(msg.id.as_str()),
                    delegate_id: None,
                    role: msg.role.as_str(),
                    created_at: msg.created_at.as_str(),
                    scrubbed_text: scrubbed,
                    term_counts: scratch_counts.clone(),
                    doc_len: effective_doc_len,
                });
            }
        }

        thread_meta.insert(
            thread.id.as_str(),
            ThreadIndexEntry {
                thread,
                scrubbed_title,
                title_doc_len,
                title_term_counts,
            },
        );
    }

    if include_delegates && role_filter.is_none_or(|r| r.eq_ignore_ascii_case("delegate")) {
        for del in delegates {
            let Some(entry) = thread_meta.get(del.parent_thread_id.as_str()) else {
                continue;
            };
            let Some(raw_summary) = del.summary.as_deref().map(str::trim).filter(|s| !s.is_empty())
            else {
                continue;
            };
            indexed_delegates += 1;
            let scrubbed = scrub_for_export_cow(raw_summary, None);
            let mut doc_len = entry.title_doc_len;
            scratch_counts.copy_from_slice(&entry.title_term_counts);
            for field in [del.provider.as_str(), del.model.as_str(), scrubbed.as_ref()] {
                for_each_token(field, &mut tok_buf, |tok| {
                    doc_len += 1;
                    if let Some(&idx) = query_term_idx.get(tok) {
                        scratch_counts[idx] += 1;
                    }
                });
            }
            let effective_doc_len = doc_len.max(1);
            total_docs += 1;
            total_doc_len += effective_doc_len;

            let mut matched_any = false;
            for (idx, &count) in scratch_counts.iter().enumerate() {
                if count > 0 {
                    df[idx] += 1;
                    matched_any = true;
                }
            }
            if matched_any {
                candidates.push(CandidateDoc {
                    kind: "delegate",
                    thread_id: del.parent_thread_id.as_str(),
                    message_id: None,
                    delegate_id: Some(del.id.as_str()),
                    role: "delegate",
                    created_at: del.updated_at.as_str(),
                    scrubbed_text: scrubbed,
                    term_counts: scratch_counts.clone(),
                    doc_len: effective_doc_len,
                });
            }
        }
    }

    // Stable sort keeps original position as the last tie breaker, including delegates.
    let mut order: Vec<_> = (0..candidates.len()).collect();
    order.sort_by(|&i, &j| {
        let (a, b) = (&candidates[i], &candidates[j]);
        b.created_at.cmp(a.created_at)
            .then_with(|| a.thread_id.cmp(b.thread_id))
            .then_with(|| a.message_id.cmp(&b.message_id))
    });
    let mut ties = vec![0; candidates.len()];
    for (ordinal, index) in order.into_iter().enumerate() {
        ties[index] = ordinal;
    }
    let mut seen = vec![false; query_trigrams.len()];
    let docs = candidates.iter_mut().enumerate().map(|(index, doc)| {
        let lower = doc.scrubbed_text.to_lowercase();
        Doc {
            alias: format!("d-{:06}", index + 1),
            len: doc.doc_len,
            tf: std::mem::take(&mut doc.term_counts),
            title_hit: thread_meta[doc.thread_id].title_term_counts.iter().map(|&n| n > 0).collect(),
            phrase_hit: total_query_terms > 1 && lower.contains(&query_lower),
            trigram_overlap: trigram_overlap(&lower, &query_trigrams, &mut seen),
            trigram_total: query_trigrams.len(),
            tie_order: ties[index],
        }
    }).collect();
    let input = Inputs { doc_count: total_docs, total_doc_len, df, docs };
    inspect(&input);
    let ranked = rank(&input, &Params { search_limit: limit, ..Params::default() });
    let total_matches = ranked.total;
    let mut scored = Vec::with_capacity(ranked.hits.len());
    for (index, rounded_score) in ranked.hits {
        let doc = &candidates[index];
        let entry = &thread_meta[doc.thread_id];
        let matched_terms: Vec<String> = input.docs[index].tf
            .iter()
            .enumerate()
            .filter(|&(_, &freq)| freq > 0)
            .map(|(idx, _)| query_terms[idx].clone())
            .collect();
        let snippet = extract_snippet(&doc.scrubbed_text, &matched_terms);
        let thread = entry.thread;
        scored.push(ThreadRagHit {
            source: "orbis".into(),
            kind: doc.kind,
            thread_id: doc.thread_id.to_owned(),
            thread_title: entry.scrubbed_title.as_ref().to_owned(),
            pinned: thread.pinned,
            starred: thread.starred,
            archived: thread.archived,
            project_id: thread.project_id.clone(),
            message_id: doc.message_id.map(str::to_owned),
            delegate_id: doc.delegate_id.map(str::to_owned),
            role: doc.role.to_owned(),
            created_at: doc.created_at.to_owned(),
            score: rounded_score,
            matched_terms,
            snippet,
        });
    }

    Ok(ThreadRagSearchResult {
        schema_version: SCHEMA_VERSION,
        ok: true,
        query: scrub_for_export(trimmed_query, None),
        indexed_threads,
        indexed_messages,
        indexed_delegates,
        total_matches,
        hits: scored,
    })
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_params(query_str: &str) -> Result<ThreadRagQuery, &'static str> {
    let mut source = None;
    let mut query: Option<String> = None;
    let mut project_id: Option<String> = None;
    let mut thread_id: Option<String> = None;
    let mut role: Option<String> = None;
    let mut limit: Option<usize> = None;
    let mut include_delegates: Option<bool> = None;

    for pair in query_str.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let val = percent_decode(v);
        match k {
            "q" | "query" => query = Some(val),
            "source" => source = Some(val),
            "project" | "project_id" => project_id = Some(val),
            "thread_id" => thread_id = Some(val),
            "role" => role = Some(val),
            "limit" => {
                let parsed = val.parse::<usize>().map_err(|_| "invalid_limit")?;
                limit = Some(parsed);
            }
            "include_delegates" => {
                include_delegates = Some(matches!(
                    val.to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                ));
            }
            _ => {}
        }
    }

    Ok(ThreadRagQuery {
        source,
        query: query.ok_or("invalid_query")?,
        project_id,
        thread_id,
        role,
        limit,
        include_delegates,
    })
}

// Bound broad searches to recent records. Explicit thread IDs bypass the page.
const THREAD_CANDIDATES: usize = 32;
const DELEGATE_CANDIDATES: usize = 64;

fn recent_threads(
    svc: &SessionService,
    project: Option<&str>,
    known: &mut HashSet<String>,
    live_only: bool,
) -> Result<Vec<ThreadRecord>, crate::runner::ServiceError> {
    let store = svc.read_store()?;
    let mut rows = store.list_metadata()?;
    known.extend(rows.iter().map(|r| r.id.clone()));
    if live_only { return Ok(Vec::new()); }
    rows.retain(|row| project.is_none_or(|id| row.project_id.as_deref() == Some(id)));
    rows.sort_unstable_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    let mut threads = Vec::new();
    for row in rows.into_iter().take(THREAD_CANDIDATES) {
        match store.get_thread(&row.id) {
            Ok(thread) if thread.project_id == row.project_id => threads.push(thread),
            Ok(_) | Err(crate::threads::StoreError::NotFound(_)) => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(threads)
}
