//! Snapshot-local inverted index for task descriptions.
use super::{StoredDocument, graph_view::is_test_path, orient_helpers::stem_lexical_term};
use cgrx_retrieval::{identifier_tokens, visit_identifier_tokens};
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap};

const NAME: u8 = 1;
const PATH: u8 = 2;
const BODY: u8 = 4;
pub(super) fn test_document(doc: &StoredDocument) -> bool {
    is_test_path(&doc.path)
        || doc.path.ends_with("_test.rs")
        || doc
            .path
            .rsplit('/')
            .next()
            .is_some_and(|p| p.starts_with("test_") || p == "tests.rs")
        || doc.qualified_name.starts_with("test_")
}
type Postings = HashMap<String, Vec<(usize, u8)>>;

// Independent shards avoid locking during tokenization or merging large maps.
// The graph owns this derived index; exact-symbol requests never build it.
pub(super) struct TaskIndex {
    shards: Vec<Postings>,
    pub(super) vectors: super::task_semantic::Vectors,
}

impl TaskIndex {
    pub(super) fn build(documents: &[StoredDocument]) -> Self {
        let chunk = documents
            .len()
            .div_ceil(rayon::current_num_threads())
            .max(1);
        Self {
            shards: documents
                .par_chunks(chunk)
                .enumerate()
                .map(|(part, docs)| {
                    let mut terms = Postings::new();
                    let mut buffer = String::new();
                    for (offset, doc) in docs.iter().enumerate() {
                        if doc.provenance != "SYNTAX" {
                            continue;
                        }
                        let id = part * chunk + offset;
                        let body = doc.search_text.as_str();
                        let mut end = body.len().min(16384);
                        while !body.is_char_boundary(end) {
                            end -= 1;
                        }
                        for (field, text) in [
                            (NAME, doc.qualified_name.as_str()),
                            (PATH, doc.path.as_str()),
                            (BODY, &body[..end]),
                        ] {
                            visit_identifier_tokens(text, &mut buffer, |token| {
                                if token.len() < 3 {
                                    return;
                                }
                                let term = stem_lexical_term(token);
                                let list = match terms.get_mut(term) {
                                    Some(list) => list,
                                    None => terms.entry(term.to_owned()).or_default(),
                                };
                                if let Some((last, mask)) = list.last_mut()
                                    && *last == id
                                {
                                    *mask |= field;
                                } else {
                                    list.push((id, field));
                                }
                            });
                        }
                    }
                    terms
                })
                .collect(),
            vectors: Default::default(),
        }
    }

    pub(super) fn select<'a>(
        &self,
        task: &str,
        docs: &'a [StoredDocument],
        mut scoped: impl FnMut(&'a str) -> bool,
    ) -> Vec<&'a StoredDocument> {
        use std::cmp::Reverse;
        let mut tokens = identifier_tokens(task);
        let aliases: Vec<_> = tokens
            .iter()
            .filter_map(|s| russian_alias(s))
            .map(str::to_owned)
            .collect();
        tokens.extend(aliases);
        let terms: BTreeSet<_> = tokens
            .iter()
            .filter(|s| {
                s.chars().count() >= 3
                    && !matches!(
                        s.as_str(),
                        "the"
                            | "for"
                            | "and"
                            | "from"
                            | "with"
                            | "when"
                            | "that"
                            | "into"
                            | "для"
                            | "при"
                            | "или"
                            | "что"
                            | "как"
                            | "без"
                            | "перед"
                            | "уже"
                    )
            })
            .map(|s| stem_lexical_term(s))
            .collect();
        let mut ranked = Vec::new();
        for shard in &self.shards {
            let mut scores = HashMap::<usize, (usize, usize, usize)>::new();
            for term in &terms {
                if let Some(list) = shard.get(*term) {
                    for &(id, mask) in list {
                        let (names, paths, bodies) = scores.entry(id).or_default();
                        *names += usize::from(mask & NAME != 0);
                        *paths += usize::from(mask & PATH != 0);
                        *bodies += usize::from(mask & (NAME | BODY) == BODY);
                    }
                }
            }
            for (id, (names, paths, bodies)) in scores {
                let doc = &docs[id];
                let body_only = names + paths == 0;
                if (body_only && bodies < 2) || !scoped(&doc.path) {
                    continue;
                }
                let symbol = doc.qualified_name.to_lowercase();
                let full = tokens
                    .iter()
                    .filter(|s| s.len() >= 4 && symbol.contains(s.as_str()))
                    .count()
                    .min(names);
                // A module and file can identify an entry point named only "main".
                let path_weight = if paths >= 2
                    && paths == terms.len()
                    && std::path::Path::new(&doc.path)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|stem| tokens.iter().any(|t| stem.eq_ignore_ascii_case(t)))
                {
                    7
                } else {
                    2
                };
                let score = 7 * names + path_weight * paths + 3 * bodies + 2 * full;
                ranked.push((
                    body_only,
                    test_document(doc),
                    Reverse(score),
                    symbol.len(),
                    doc.path.as_str(),
                    doc.span_start,
                    id,
                ));
            }
        }
        ranked.sort_unstable();
        ranked.into_iter().map(|row| &docs[row.6]).collect()
    }
}

#[test]
fn matching_module_and_filename_outrank_a_partial_symbol() {
    let mut docs = Vec::new();
    for (path, body) in [
        ("auth.py", "def prepare(): pass"),
        ("deploy/chat/prepare.py", "def main(): pass"),
    ] {
        docs.extend(
            super::extraction::extract_path(path, body.as_bytes())
                .unwrap()
                .documents,
        );
    }
    let index = TaskIndex::build(&docs);
    let first = |task| index.select(task, &docs, |_| true)[0].path.as_str();
    assert_eq!(first("chat prepare"), "deploy/chat/prepare.py");
    assert_eq!(first("prepare"), "auth.py");
}

// Conservative query expansion for common development vocabulary. Keep
// original words for localized source text. Memory always sees the raw task.
pub(super) fn russian_alias(word: &str) -> Option<&'static str> {
    if matches!(
        word,
        "прав" | "права" | "право" | "правам" | "правами" | "правах"
    ) {
        return Some("permission");
    }
    ROOTS
        .iter()
        .find_map(|&(prefix, alias)| word.starts_with(prefix).then_some(alias))
}

pub(super) fn vocabulary() -> Vec<String> {
    ROOTS
        .iter()
        .map(|(_, word)| word.to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

const ROOTS: &[(&str, &str)] = &[
    ("админ", "admin"),
    ("пользовател", "user"),
    ("профил", "profile"),
    ("аккаунт", "account"),
    ("уведомлен", "notification"),
    ("непрочитан", "unread"),
    ("счётчик", "count"),
    ("счетчик", "count"),
    ("документ", "document"),
    ("договор", "contract"),
    ("контракт", "contract"),
    ("подписант", "signer"),
    ("подписан", "sign"),
    ("подписат", "sign"),
    ("подпись", "signature"),
    ("подписи", "signature"),
    ("артист", "artist"),
    ("лейбл", "label"),
    ("назнач", "assign"),
    ("удал", "delete"),
    ("подтвержд", "confirm"),
    ("дат", "date"),
    ("начал", "start"),
    ("стар", "legacy"),
    ("обновлен", "refresh"),
    ("обнови", "refresh"),
    ("панел", "dashboard"),
    ("дашборд", "dashboard"),
    ("ошиб", "error"),
    ("сообщен", "message"),
    ("токен", "token"),
    ("доступ", "access"),
    ("выбран", "selected"),
    ("почт", "email"),
    ("чтен", "read"),
    ("сохран", "save"),
    ("загруз", "load"),
    ("сервер", "server"),
    ("оплат", "payment"),
    ("платеж", "payment"),
    ("платёж", "payment"),
    ("хостинг", "hosting"),
    ("срок", "due"),
    ("напоминан", "reminder"),
    ("достав", "delivery"),
    ("владел", "owner"),
    ("поиск", "search"),
    ("файл", "file"),
    ("проект", "project"),
    ("задач", "task"),
    ("парол", "password"),
    ("сесси", "session"),
    ("список", "list"),
    ("запрос", "request"),
    ("проверк", "check"),
    ("заказ", "order"),
    ("отчёт", "report"),
    ("настройк", "settings"),
    ("кабинет", "dashboard"),
    ("просмотр", "view"),
    ("релиз", "release"),
    ("статистик", "stats"),
    ("медиа", "media"),
    ("хранилищ", "storage"),
    ("авторизац", "auth"),
    ("секрет", "secret"),
    ("подключен", "connection"),
    ("событи", "event"),
    ("авари", "incident"),
    ("инцидент", "incident"),
    ("состояни", "status"),
    ("статус", "status"),
    ("дней", "days"),
];
