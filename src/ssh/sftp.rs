//! The file transfer (SFTP) of a connection. For now only its start: ede
//! greets the server, and the server's answer shows that the login is done.

/// ede's greeting (`SSH_FXP_INIT`), which offers version 3.
pub(super) const GREETING: [u8; 9] = [0, 0, 0, 5, 1, 0, 0, 0, 3];
/// The type of the server's answer (`SSH_FXP_VERSION`).
const VERSION: u8 = 2;
/// The largest packet that ede takes.
const PACKET: usize = 256 * 1024;

/// The first bytes that a server sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Start {
    /// More has to come.
    Incomplete,
    /// The answer to the greeting.
    Greeted,
    /// Something else. A program that starts at the login printed text.
    Garbled,
}

/// Look at what a server sent since the login.
pub(super) fn start(received: &[u8]) -> Start {
    let Some(length) = received.first_chunk() else {
        return Start::Incomplete;
    };
    let length = u32::from_be_bytes(*length) as usize;
    let is_answer = received.get(4).is_none_or(|kind| *kind == VERSION);
    // The type and a version number are five bytes.
    if !(5..=PACKET).contains(&length) || !is_answer {
        Start::Garbled
    } else if received.len() < 4 + length {
        Start::Incomplete
    } else {
        Start::Greeted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_told_from_text() {
        let answer = [0, 0, 0, 7, 2, 0, 0, 0, 3, b'x', b'y'];
        for end in 0..answer.len() {
            assert_eq!(start(&answer[..end]), Start::Incomplete, "{end}");
        }
        assert_eq!(start(&answer), Start::Greeted);
        assert_eq!(start(&[&answer[..], b"more"].concat()), Start::Greeted);
        assert_eq!(start(b"Wel"), Start::Incomplete);
        assert_eq!(start(b"Welcome"), Start::Garbled);
        assert_eq!(start(&[0, 0, 0, 5, 101]), Start::Garbled, "another type");
        assert_eq!(start(&[0, 0, 0, 4]), Start::Garbled, "too short");
        assert_eq!(start(&[0, 4, 0, 0]), Start::Incomplete, "256 KiB");
        assert_eq!(start(&[0, 4, 0, 1]), Start::Garbled, "over 256 KiB");
    }
}
