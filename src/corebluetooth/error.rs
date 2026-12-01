use std::io;

use corebluetooth::error::{CBATTError, CBError};

use crate::error::{AttError, ErrorKind, SysError};

impl SysError {
    pub(crate) fn from_kind_and_error(kind: ErrorKind, error: corebluetooth::Error) -> Self {
        Self::new(kind, Some(Box::new(error)), String::new())
    }
}

impl From<async_broadcast::RecvError> for SysError {
    fn from(err: async_broadcast::RecvError) -> Self {
        Self::new(ErrorKind::Internal, Some(Box::new(err)), "receiving delegate event")
    }
}

#[cfg(feature = "l2cap")]
impl From<oneshot::RecvError> for SysError {
    fn from(_: oneshot::RecvError) -> Self {
        Self::new(ErrorKind::Internal, None, "receiving L2CAP connection event")
    }
}

impl From<corebluetooth::Error> for SysError {
    fn from(err: corebluetooth::Error) -> Self {
        Self::new(kind_from_corebluetooth(err.kind()), Some(Box::new(err)), String::new())
    }
}

impl From<io::Error> for SysError {
    fn from(err: io::Error) -> Self {
        Self::new(ErrorKind::Other, Some(Box::new(err)), String::new())
    }
}

fn kind_from_corebluetooth(value: corebluetooth::error::ErrorKind) -> ErrorKind {
    match value {
        corebluetooth::error::ErrorKind::Bluetooth(code) => match code {
            CBError::OperationNotSupported => ErrorKind::NotSupported,
            CBError::NotConnected | CBError::PeripheralDisconnected => ErrorKind::NotConnected,
            CBError::ConnectionTimeout | CBError::EncryptionTimedOut => ErrorKind::Timeout,
            CBError::InvalidParameters | CBError::InvalidHandle | CBError::UUIDNotAllowed | CBError::UnknownDevice => {
                ErrorKind::InvalidParameter
            }
            CBError::ConnectionFailed
            | CBError::PeerRemovedPairingInformation
            | CBError::ConnectionLimitReached
            | CBError::TooManyLEPairedDevices => ErrorKind::ConnectionFailed,
            CBError::Unknown | CBError::OutOfSpace | CBError::OperationCancelled | CBError::AlreadyAdvertising => {
                ErrorKind::Other
            }
            _ => ErrorKind::Other,
        },
        corebluetooth::error::ErrorKind::ATT(CBATTError(code)) => {
            if let Ok(code) = u8::try_from(code) {
                ErrorKind::Protocol(AttError::from(code))
            } else {
                ErrorKind::Other
            }
        }
        corebluetooth::error::ErrorKind::Other => ErrorKind::Other,
    }
}
