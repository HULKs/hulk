pub(crate) fn format_error_chain(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        let source_message = error.to_string();
        let already_rendered = message == source_message
            || message
                .strip_suffix(&source_message)
                .is_some_and(|prefix| prefix.ends_with(": "));
        if !already_rendered {
            message.push_str(": ");
            message.push_str(&source_message);
        }
        source = error.source();
    }
    message
}
