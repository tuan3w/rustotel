//! HPACK header compression (RFC 7541), as much as a gRPC client needs.
//!
//! * [`Decoder`]: complete: all five representations, the dynamic table with size updates and
//!   eviction, Huffman strings. Every length it trusts is bounded.
//! * [`encoder`]: the two fixed shapes of the request headers (indexed, and literal without
//!   indexing). It never writes to the peer's dynamic table, so it keeps no state.

mod decoder;
pub(super) mod encoder;
mod table;

use super::huffman::HuffmanError;
use std::fmt;

pub(super) use decoder::Decoder;

/// A header block the decoder rejects. RFC 7541 requires the connection to be closed after any
/// of these, since the dynamic table can no longer be trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HpackError {
    /// The block ends inside a field.
    Truncated,
    /// An integer does not fit the five continuation bytes accepted.
    IntegerOverflow,
    /// Index 0 or beyond the end of the dynamic table.
    InvalidIndex,
    /// An invalid Huffman string.
    Huffman(HuffmanError),
    /// A dynamic table size update above the limit this decoder advertised.
    TableSizeAboveLimit,
    /// A dynamic table size update after the first field of the block.
    LateTableSizeUpdate,
    /// A string or the whole header list is larger than the limit.
    TooLarge,
}

impl fmt::Display for HpackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HpackError::Truncated => f.write_str("header block ends inside a field"),
            HpackError::IntegerOverflow => f.write_str("integer too large in header block"),
            HpackError::InvalidIndex => f.write_str("invalid header table index"),
            HpackError::Huffman(HuffmanError::Eos) => f.write_str("EOS in a Huffman string"),
            HpackError::Huffman(HuffmanError::Padding) => {
                f.write_str("invalid padding of a Huffman string")
            }
            HpackError::TableSizeAboveLimit => {
                f.write_str("dynamic table size update above the advertised limit")
            }
            HpackError::LateTableSizeUpdate => {
                f.write_str("dynamic table size update after a header field")
            }
            HpackError::TooLarge => f.write_str("header list too large"),
        }
    }
}

impl std::error::Error for HpackError {}

#[cfg(test)]
mod tests;
