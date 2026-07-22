use crate::backend::StudyQuery;

use super::record::InstanceRecord;

// ---------------------------------------------------------------------------
// StudyQuery filtering
// ---------------------------------------------------------------------------

/// Reachable from `backend_impl.rs` (`query_studies` / `query_studies_with_progress`),
/// outside the `parser` module.
pub(in crate::backend::filesystem) fn record_matches_query(
    rec: &InstanceRecord,
    query: &StudyQuery,
) -> bool {
    if let Some(pn) = &query.patient_name
        && !pn.is_empty()
        && !matches_wildcard(pn, &rec.patient_name)
    {
        return false;
    }
    if let Some(pid) = &query.patient_id
        && !pid.is_empty()
        && !matches_wildcard(pid, &rec.patient_id)
    {
        return false;
    }
    if let Some(modality) = &query.modality
        && !modality.is_empty()
        && !rec.modality.eq_ignore_ascii_case(modality)
    {
        return false;
    }
    if let Some(acc) = &query.accession_number
        && !acc.is_empty()
        && !matches_wildcard(acc, &rec.accession_number)
    {
        return false;
    }
    if let Some(desc) = &query.study_description
        && !desc.is_empty()
        && !matches_wildcard(desc, &rec.study_description)
    {
        return false;
    }
    if let Some(from) = &query.date_from
        && !from.is_empty()
        && !rec.study_date.is_empty()
        && rec.study_date.as_str() < from.as_str()
    {
        return false;
    }
    if let Some(to) = &query.date_to
        && !to.is_empty()
        && !rec.study_date.is_empty()
        && rec.study_date.as_str() > to.as_str()
    {
        return false;
    }
    true
}

fn matches_wildcard(pattern: &str, value: &str) -> bool {
    let value_upper = value.to_uppercase();
    let pattern_upper = pattern.to_uppercase();
    wildcard_match(&pattern_upper, &value_upper)
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    wildcard_match_inner(&p, &v)
}

fn wildcard_match_inner(p: &[char], v: &[char]) -> bool {
    match (p.first(), v.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            wildcard_match_inner(&p[1..], v) || (!v.is_empty() && wildcard_match_inner(p, &v[1..]))
        }
        (Some('?'), Some(_)) => wildcard_match_inner(&p[1..], &v[1..]),
        (Some(pc), Some(vc)) if pc == vc => wildcard_match_inner(&p[1..], &v[1..]),
        _ => false,
    }
}
