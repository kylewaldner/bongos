//! Serde adapters that store a [`Timestamp`] the ways the bongos files store one, for
//! `#[serde(with = "bongos_core::time::serde_as::unix_millis_i64")]` and its siblings.

/// A [`Timestamp`] as a plain signed integer of milliseconds since the Unix epoch.
///
/// [`Timestamp`]: super::Timestamp
pub mod unix_millis_i64 {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::time::Timestamp;

    pub fn serialize<S: Serializer>(
        timestamp: &Timestamp,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(timestamp.unix_millis())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        i64::deserialize(deserializer).map(Timestamp::from_unix_millis)
    }
}

/// A [`Timestamp`] as an unsigned integer of milliseconds since the Unix epoch. An instant
/// before the epoch, or one past `i64::MAX` milliseconds, is an error.
///
/// [`Timestamp`]: super::Timestamp
pub mod unix_millis_u64 {
    use serde::{Deserialize, Deserializer, Serializer, de, ser};

    use crate::time::Timestamp;

    pub fn serialize<S: Serializer>(
        timestamp: &Timestamp,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let millis = u64::try_from(timestamp.unix_millis())
            .map_err(|_| ser::Error::custom("a timestamp before the Unix epoch"))?;
        serializer.serialize_u64(millis)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        let millis = u64::deserialize(deserializer)?;
        i64::try_from(millis)
            .map(Timestamp::from_unix_millis)
            .map_err(|_| de::Error::custom("milliseconds past the end of the timestamp range"))
    }
}

/// A [`Timestamp`] as an unsigned integer of whole seconds since the Unix epoch. Writing drops
/// the milliseconds; an instant before the epoch, or a count of seconds past the range, is an
/// error.
///
/// [`Timestamp`]: super::Timestamp
pub mod unix_seconds_u64 {
    use serde::{Deserialize, Deserializer, Serializer, de, ser};

    use crate::time::Timestamp;

    pub fn serialize<S: Serializer>(
        timestamp: &Timestamp,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let seconds = u64::try_from(timestamp.unix_seconds())
            .map_err(|_| ser::Error::custom("a timestamp before the Unix epoch"))?;
        serializer.serialize_u64(seconds)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        let seconds = u64::deserialize(deserializer)?;
        i64::try_from(seconds)
            .ok()
            .and_then(|seconds| seconds.checked_mul(1000))
            .map(Timestamp::from_unix_millis)
            .ok_or_else(|| de::Error::custom("seconds past the end of the timestamp range"))
    }
}
