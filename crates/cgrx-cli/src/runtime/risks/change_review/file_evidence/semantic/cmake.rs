// shortcut: recognize local command invocations and delimiters, upgrade with a CMake parser for argument semantics.
pub(super) fn calls(input: &str) -> Option<(usize, usize)> {
    let mut rest = input.as_bytes();
    let mut depth = 0usize;
    let (mut process, mut external) = (0, 0);
    while let Some((&byte, tail)) = rest.split_first() {
        let token = rest;
        rest = tail;
        match byte {
            b if b.is_ascii_whitespace() => {}
            b'#' => {
                if let Some((equals, body)) = bracket(rest) {
                    rest = bracket_end(body, equals)?;
                } else {
                    rest = rest
                        .iter()
                        .position(|&b| b == b'\n')
                        .map_or(&[], |end| &rest[end..]);
                }
            }
            b'"' if depth > 0 => loop {
                let (&b, tail) = rest.split_first()?;
                rest = tail;
                match b {
                    b'"' => break,
                    b'\\' => rest = rest.get(1..)?,
                    _ => {}
                }
            },
            b'[' if depth > 0 => {
                if let Some((equals, body)) = bracket(token) {
                    rest = bracket_end(body, equals)?;
                }
            }
            b'\\' if depth > 0 => rest = rest.get(1..)?,
            b'(' if depth > 0 => depth += 1,
            b')' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let end = rest
                    .iter()
                    .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_')
                    .count();
                let name = &token[..=end];
                rest = rest[end..].trim_ascii_start().strip_prefix(b"(")?;
                depth = 1;
                process += usize::from(name.eq_ignore_ascii_case(b"execute_process"));
                external += usize::from(
                    [b"include".as_slice(), b"add_subdirectory", b"find_package"]
                        .iter()
                        .any(|candidate| name.eq_ignore_ascii_case(candidate)),
                );
            }
            _ => return None,
        }
    }
    (depth == 0).then_some((process, external))
}

fn bracket(input: &[u8]) -> Option<(usize, &[u8])> {
    let tail = input.strip_prefix(b"[")?;
    let equals = tail.iter().take_while(|&&b| b == b'=').count();
    Some((equals, tail[equals..].strip_prefix(b"[")?))
}

fn bracket_end(mut input: &[u8], equals: usize) -> Option<&[u8]> {
    while let Some(end) = input.iter().position(|&b| b == b']') {
        input = &input[end + 1..];
        if input.get(equals) == Some(&b']') && input[..equals].iter().all(|&b| b == b'=') {
            return Some(&input[equals + 1..]);
        }
    }
    None
}
