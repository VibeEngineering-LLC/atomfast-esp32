//! Owned BLE event for transfer from the callback to the queue consumer.

#![forbid(unsafe_code)]

use atomfast_core::decoder::{Notification, Session, CHARACTERISTIC, SERVICE};

#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub session: Session,
    pub at_us: u64,
    pub handle: u16,
    #[cfg(all(feature = "f1", target_os = "espidf"))]
    pub(crate) observed: u64,
    payload: Option<[u8; 13]>,
}

impl Frame {
    /// Use the subscription's session and verify the service, characteristic
    /// and format 1 before capture. The callback buffer can then be released.
    pub fn capture(session: Session, at_us: u64, handle: u16, value: &[u8]) -> Self {
        Self {
            session,
            at_us,
            handle,
            #[cfg(all(feature = "f1", target_os = "espidf"))]
            observed: 0,
            payload: value.try_into().ok(),
        }
    }

    /// Represent every malformed length by an empty slice so the decoder
    /// still checks the session first and never accepts a truncated prefix.
    pub fn notification(&self) -> Notification<'_> {
        Notification {
            session: self.session,
            service: SERVICE,
            characteristic: CHARACTERISTIC,
            version: 1,
            payload: self.payload.as_ref().map_or(&[], |raw| raw.as_slice()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomfast_core::decoder::{decode, DecodeError};

    const SESSION: Session = Session {
        device: 7,
        selection: 8,
        connection: 9,
    };

    #[test]
    fn owns_callback_bytes_and_metadata() {
        let mut buffer = [0; 13];
        buffer[9..].copy_from_slice(&[0xff, 0xff, 100, 0xf6]);
        let expected = buffer;
        let frame = Frame::capture(SESSION, u64::MAX, 42, &buffer);
        buffer.fill(0);
        assert_eq!(frame.session, SESSION);
        assert_eq!(frame.at_us, u64::MAX);
        assert_eq!(frame.handle, 42);
        let sample = decode(Some(SESSION), frame.notification()).unwrap();
        assert_eq!(sample.raw, expected);
        assert_eq!(sample.pulses_2s, u16::MAX);
        assert_eq!(sample.temp_c, -10);
    }

    #[test]
    fn only_exact_length_decodes_even_with_a_valid_prefix() {
        let bytes = [0; 269];
        for len in [0, 12, 13, 14, 269] {
            let frame = Frame::capture(SESSION, 0, 1, &bytes[..len]);
            let result = decode(Some(SESSION), frame.notification());
            if len == 13 {
                assert_eq!(result.unwrap().raw, [0; 13]);
            } else {
                assert_eq!(result, Err(DecodeError::WrongLength));
            }
        }
    }

    #[test]
    fn queued_frame_keeps_old_session_even_for_malformed_input() {
        let active = Session {
            connection: 10,
            ..SESSION
        };
        for len in [13, 14] {
            let frame = Frame::capture(SESSION, 1, 42, &[0; 14][..len]);
            assert_eq!(
                decode(Some(active), frame.notification()),
                Err(DecodeError::StaleConnection)
            );
        }
    }
}
