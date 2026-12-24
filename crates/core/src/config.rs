// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration schema, as bytes.
//!
//! The configuration is stored in the segment header and in the generation
//! manifest, so it has to survive a round trip through a file and a change
//! of architecture. It is therefore encoded field by field, little-endian,
//! with an explicit length and a checksum — never transmuted, and never
//! `#[repr(C)]`.
//!
//! The reason a configuration is a *schema* and not a set of loose fields is
//! that it is part of the format version: a reader must be able to tell
//! that the configuration it is looking at is one it understands, and must
//! refuse the rest rather than misread it.

use alloc::vec::Vec;

use crate::CoreError;
use crate::traits::CoreConfig;

/// The magic at the front of an encoded configuration.
pub const CONFIG_MAGIC: &[u8; 4] = b"RGCF";
/// The version of the encoding itself.
pub const CONFIG_ENCODING: u16 = 1;
/// The number of bytes an encoded configuration occupies.
pub const CONFIG_ENCODED_LEN: usize = 96;

/// Why a configuration was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// The magic did not match.
    BadMagic,
    /// The encoding version is not one this reader knows.
    BadVersion,
    /// The buffer is too short or too long.
    BadLength,
    /// The checksum disagrees.
    BadChecksum,
    /// The fields are outside their permitted ranges.
    BadRange,
}

impl core::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            Self::BadMagic => "not a configuration",
            Self::BadVersion => "unsupported configuration encoding",
            Self::BadLength => "wrong configuration length",
            Self::BadChecksum => "configuration checksum mismatch",
            Self::BadRange => "configuration fields out of range",
        };
        f.write_str(s)
    }
}

/// The configuration, as the bytes the format stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodedConfig {
    pub bytes: [u8; CONFIG_ENCODED_LEN],
}

impl EncodedConfig {
    /// Encode a configuration.
    pub fn encode(cfg: &CoreConfig) -> Result<Self, ConfigError> {
        let mut b = [0u8; CONFIG_ENCODED_LEN];
        b[0..4].copy_from_slice(CONFIG_MAGIC);
        b[4..6].copy_from_slice(&CONFIG_ENCODING.to_le_bytes());
        b[6..8].copy_from_slice(&0u16.to_le_bytes()); // reserved
        // chunking
        b[8..10].copy_from_slice(&cfg.chunk_tokens_min.to_le_bytes());
        b[10..12].copy_from_slice(&cfg.chunk_tokens_max.to_le_bytes());
        b[12] = cfg.chunk_overlap_q8;
        b[13] = cfg.per_file_cap;
        // candidate caps
        b[14..16].copy_from_slice(&cfg.rrf_k.to_le_bytes());
        b[16..18].copy_from_slice(&cfg.lexical_k.to_le_bytes());
        b[18..20].copy_from_slice(&cfg.dense_k.to_le_bytes());
        b[20..22].copy_from_slice(&cfg.rrf_out.to_le_bytes());
        b[22..24].copy_from_slice(&cfg.rerank_k.to_le_bytes());
        // bm25, in Q16.16 — the whole fraction, not a truncation of it
        b[24..28].copy_from_slice(&(cfg.bm25.k1 as u32).to_le_bytes());
        b[28..32].copy_from_slice(&(cfg.bm25.b as u32).to_le_bytes());
        // field weights, Q0.8 — 256 is 1.0, so each one needs 16 bits
        for (i, w) in cfg.field_weights_q8.iter().enumerate() {
            b[32 + i * 2..34 + i * 2].copy_from_slice(&w.to_le_bytes());
        }
        // limits
        b[48..52].copy_from_slice(&cfg.scratch_bytes.to_le_bytes());
        b[52..56].copy_from_slice(&cfg.ram_ceiling_mb.to_le_bytes());
        b[56..58].copy_from_slice(&cfg.min_coverage_permille.to_le_bytes());
        b[58..60].copy_from_slice(&0u16.to_le_bytes()); // reserved
        // the checksum, over everything before it
        let sum = crate::hash::fnv1a_64(&b[..88]);
        b[88..96].copy_from_slice(&sum.to_le_bytes());
        Ok(Self { bytes: b })
    }

    /// Decode a configuration.
    pub fn decode(bytes: &[u8]) -> Result<CoreConfig, ConfigError> {
        if bytes.len() < CONFIG_ENCODED_LEN {
            return Err(ConfigError::BadLength);
        }
        if &bytes[0..4] != CONFIG_MAGIC {
            return Err(ConfigError::BadMagic);
        }
        let version = u16::from_le_bytes(bytes[4..6].try_into().unwrap());
        if version != CONFIG_ENCODING {
            return Err(ConfigError::BadVersion);
        }
        let sum = u64::from_le_bytes(bytes[88..96].try_into().unwrap());
        if sum != crate::hash::fnv1a_64(&bytes[..88]) {
            return Err(ConfigError::BadChecksum);
        }
        let mut weights = [0u16; 8];
        for (i, w) in weights.iter_mut().enumerate() {
            *w = u16::from_le_bytes(bytes[32 + i * 2..34 + i * 2].try_into().unwrap());
        }
        let cfg = CoreConfig {
            chunk_tokens_min: u16::from_le_bytes(bytes[8..10].try_into().unwrap()),
            chunk_tokens_max: u16::from_le_bytes(bytes[10..12].try_into().unwrap()),
            chunk_overlap_q8: bytes[12],
            per_file_cap: bytes[13],
            rrf_k: u16::from_le_bytes(bytes[14..16].try_into().unwrap()),
            lexical_k: u16::from_le_bytes(bytes[16..18].try_into().unwrap()),
            dense_k: u16::from_le_bytes(bytes[18..20].try_into().unwrap()),
            rrf_out: u16::from_le_bytes(bytes[20..22].try_into().unwrap()),
            rerank_k: u16::from_le_bytes(bytes[22..24].try_into().unwrap()),
            bm25: crate::bm25::Bm25 {
                k1: i64::from(u32::from_le_bytes(bytes[24..28].try_into().unwrap())),
                b: i64::from(u32::from_le_bytes(bytes[28..32].try_into().unwrap())),
            },
            field_weights_q8: weights,
            scratch_bytes: u32::from_le_bytes(bytes[48..52].try_into().unwrap()),
            ram_ceiling_mb: u32::from_le_bytes(bytes[52..56].try_into().unwrap()),
            min_coverage_permille: u16::from_le_bytes(bytes[56..58].try_into().unwrap()),
        };
        if cfg.validate().is_err() {
            return Err(ConfigError::BadRange);
        }
        Ok(cfg)
    }

    /// The bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Encode a configuration into a buffer.
pub fn encode_config(cfg: &CoreConfig, out: &mut [u8]) -> Result<usize, ConfigError> {
    if out.len() < CONFIG_ENCODED_LEN {
        return Err(ConfigError::BadLength);
    }
    let enc = EncodedConfig::encode(cfg)?;
    out[..CONFIG_ENCODED_LEN].copy_from_slice(&enc.bytes);
    Ok(CONFIG_ENCODED_LEN)
}

/// Decode a configuration from a buffer.
pub fn decode_config(bytes: &[u8]) -> Result<CoreConfig, ConfigError> {
    EncodedConfig::decode(bytes)
}

/// The schema of the configuration: what it is and how long it is.
///
/// A caller can ask a schema what it can hold without knowing the fields.
pub trait ConfigSchema {
    fn schema_version(&self) -> u16;
    fn encoded_len(&self) -> usize;
}

/// The configuration's own schema.
pub const CONFIG_SCHEMA: ConfigSchemaImpl = ConfigSchemaImpl;

#[derive(Debug, Clone, Copy)]
pub struct ConfigSchemaImpl;

impl ConfigSchema for ConfigSchemaImpl {
    fn schema_version(&self) -> u16 {
        CONFIG_ENCODING
    }

    fn encoded_len(&self) -> usize {
        CONFIG_ENCODED_LEN
    }
}

/// The configuration as the core's `CoreError` reports it.
pub fn decode_config_core(bytes: &[u8]) -> Result<CoreConfig, CoreError> {
    decode_config(bytes).map_err(|e| match e {
        ConfigError::BadMagic => CoreError::BadMagic,
        ConfigError::BadVersion => CoreError::UnsupportedVersion {
            found: u32::from(CONFIG_ENCODING) + 1,
            supported: u32::from(CONFIG_ENCODING),
        },
        ConfigError::BadLength => CoreError::Truncated,
        ConfigError::BadChecksum => CoreError::ChecksumMismatch,
        ConfigError::BadRange => CoreError::Malformed("config: fields out of range"),
    })
}

/// A configuration with every field at its default.
pub fn default_config() -> CoreConfig {
    CoreConfig::DEFAULT
}

/// The configuration as bytes.
pub fn default_config_bytes() -> Vec<u8> {
    EncodedConfig::encode(&CoreConfig::DEFAULT)
        .expect("the default configuration is valid")
        .bytes
        .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_configuration_round_trips() {
        let cfg = CoreConfig::DEFAULT;
        let enc = EncodedConfig::encode(&cfg).unwrap();
        assert_eq!(enc.as_bytes().len(), CONFIG_ENCODED_LEN);
        assert_eq!(EncodedConfig::decode(enc.as_bytes()).unwrap(), cfg);
    }

    #[test]
    fn the_encoding_is_stable() {
        // The same configuration must produce the same bytes on every
        // platform and every run: the segment CRC depends on it.
        let a = EncodedConfig::encode(&CoreConfig::DEFAULT).unwrap();
        let b = EncodedConfig::encode(&CoreConfig::DEFAULT).unwrap();
        assert_eq!(a.as_bytes(), b.as_bytes());
    }

    #[test]
    fn a_wrong_magic_is_refused() {
        let mut enc = EncodedConfig::encode(&CoreConfig::DEFAULT).unwrap();
        enc.bytes[0] = b'X';
        assert_eq!(
            EncodedConfig::decode(enc.as_bytes()),
            Err(ConfigError::BadMagic)
        );
    }

    #[test]
    fn a_wrong_version_is_refused() {
        let mut enc = EncodedConfig::encode(&CoreConfig::DEFAULT).unwrap();
        enc.bytes[4] = 9;
        let sum = crate::hash::fnv1a_64(&enc.bytes[..88]);
        enc.bytes[88..96].copy_from_slice(&sum.to_le_bytes());
        assert_eq!(
            EncodedConfig::decode(enc.as_bytes()),
            Err(ConfigError::BadVersion)
        );
    }

    #[test]
    fn a_torn_configuration_is_refused() {
        let mut enc = EncodedConfig::encode(&CoreConfig::DEFAULT).unwrap();
        enc.bytes[9] ^= 0x01; // chunk_tokens_min
        assert_eq!(
            EncodedConfig::decode(enc.as_bytes()),
            Err(ConfigError::BadChecksum)
        );
    }

    #[test]
    fn a_short_buffer_is_refused() {
        assert_eq!(
            EncodedConfig::decode(&[0u8; 10]),
            Err(ConfigError::BadLength)
        );
    }

    #[test]
    fn an_out_of_range_configuration_is_refused() {
        let mut cfg = CoreConfig::DEFAULT;
        cfg.chunk_overlap_q8 = 200;
        let enc = EncodedConfig::encode(&cfg).unwrap();
        assert_eq!(
            EncodedConfig::decode(enc.as_bytes()),
            Err(ConfigError::BadRange)
        );
    }

    #[test]
    fn the_buffer_form_agrees_with_the_slice_form() {
        let cfg = CoreConfig::DEFAULT;
        let mut buf = [0u8; CONFIG_ENCODED_LEN];
        let n = encode_config(&cfg, &mut buf).unwrap();
        assert_eq!(n, CONFIG_ENCODED_LEN);
        assert_eq!(decode_config(&buf).unwrap(), cfg);
        assert_eq!(decode_config_core(&buf).unwrap(), cfg);
    }

    #[test]
    fn the_schema_says_what_it_can_hold() {
        assert_eq!(CONFIG_SCHEMA.schema_version(), CONFIG_ENCODING);
        assert_eq!(CONFIG_SCHEMA.encoded_len(), CONFIG_ENCODED_LEN);
    }

    #[test]
    fn the_default_bytes_decode_back() {
        let bytes = default_config_bytes();
        assert_eq!(bytes.len(), CONFIG_ENCODED_LEN);
        assert_eq!(decode_config(&bytes).unwrap(), CoreConfig::DEFAULT);
    }
}
