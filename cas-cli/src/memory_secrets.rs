pub(crate) struct Found {
    pub(crate) field: &'static str,
    pub(crate) kind: &'static str,
}

pub(crate) fn find(title: Option<&str>, content: Option<&str>) -> Option<Found> {
    [("title", title), ("content", content)]
        .into_iter()
        .find_map(|(field, text)| {
            crate::qa_evidence::first_secret(text?).map(|kind| Found { field, kind })
        })
}

pub(crate) fn refusal(found: &Found, outcome: &str) -> String {
    format!(
        "Nothing was {outcome}: the memory's {} holds {}. Memories are searched, synced and \
         shared, so credentials do not belong in them. Keep the value in the secret store: ask \
         the operator with `coordination action=message target=operator kind=secret \
         summary=<NAME> message=<what it is for>`; Commander saves it under {} and you get the \
         path, never the value. Then write the memory again with that path in place of the value.",
        found.field,
        found.kind,
        crate::config::DEFAULT_SECRETS_DESTINATION,
    )
}
