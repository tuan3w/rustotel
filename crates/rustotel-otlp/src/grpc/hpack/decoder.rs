//! Decoding of header blocks, RFC 7541 sections 3 and 6.

use super::table::DynamicTable;
use super::HpackError;
use crate::grpc::huffman;

/// Decodes the header blocks of one connection; the dynamic table lives as long as it does.
pub(in crate::grpc) struct Decoder {
    table: DynamicTable,
    /// `SETTINGS_HEADER_TABLE_SIZE` this side advertised: the peer may not exceed it.
    max_table_size: usize,
    /// Bound for one string and for the size of a header list (name + value + 32 per field).
    max_list_size: usize,
    name: Vec<u8>,
    value: Vec<u8>,
}

/// Field-size overhead of the header list size of RFC 9113 section 6.5.2.
const FIELD_OVERHEAD: usize = 32;

impl Decoder {
    pub(in crate::grpc) fn new(max_table_size: usize, max_list_size: usize) -> Self {
        Decoder {
            table: DynamicTable::new(max_table_size),
            max_table_size,
            max_list_size,
            name: Vec::new(),
            value: Vec::new(),
        }
    }

    /// Current size of the dynamic table in the RFC's accounting.
    #[cfg(test)]
    pub(in crate::grpc) fn table_size(&self) -> usize {
        self.table.size()
    }

    /// Decodes one complete header block, calling `emit(name, value)` for every field in order.
    ///
    /// # Errors
    ///
    /// Any [`HpackError`]; the decoder must not be used afterwards.
    pub(in crate::grpc) fn decode(
        &mut self,
        mut block: &[u8],
        mut emit: impl FnMut(&[u8], &[u8]),
    ) -> Result<(), HpackError> {
        let mut list_size = 0usize;
        let mut first_field = true;
        while let Some(&first) = block.first() {
            if first & 0x80 != 0 {
                let (index, rest) = read_int(block, 7)?;
                block = rest;
                let (name, value) = self.table.get(index)?;
                charge(&mut list_size, name, value, self.max_list_size)?;
                emit(name, value);
            } else if first & 0xe0 == 0x20 {
                if !first_field {
                    return Err(HpackError::LateTableSizeUpdate);
                }
                let (size, rest) = read_int(block, 5)?;
                block = rest;
                if size > self.max_table_size {
                    return Err(HpackError::TableSizeAboveLimit);
                }
                self.table.set_max_size(size);
                continue;
            } else {
                let indexed = first & 0x40 != 0;
                let (name_index, rest) = read_int(block, if indexed { 6 } else { 4 })?;
                let (name, rest) = if name_index == 0 {
                    read_string(rest, &mut self.name, self.max_list_size)?
                } else {
                    let (name, _) = self.table.get(name_index)?;
                    self.name.clear();
                    self.name.extend_from_slice(name);
                    (self.name.as_slice(), rest)
                };
                let (value, rest) = read_string(rest, &mut self.value, self.max_list_size)?;
                block = rest;
                charge(&mut list_size, name, value, self.max_list_size)?;
                emit(name, value);
                if indexed {
                    self.table.insert(name, value);
                }
            }
            first_field = false;
        }
        Ok(())
    }
}

fn charge(
    list_size: &mut usize,
    name: &[u8],
    value: &[u8],
    limit: usize,
) -> Result<(), HpackError> {
    *list_size += name.len() + value.len() + FIELD_OVERHEAD;
    if *list_size > limit {
        return Err(HpackError::TooLarge);
    }
    Ok(())
}

/// An integer with an `prefix`-bit prefix (section 5.1) and the bytes after it. Values beyond
/// 2^35 are rejected: no length or table size this client accepts comes close.
fn read_int(input: &[u8], prefix: u32) -> Result<(usize, &[u8]), HpackError> {
    let mask = (1u8 << prefix) - 1;
    let (&first, mut rest) = input.split_first().ok_or(HpackError::Truncated)?;
    let mut value = u64::from(first & mask);
    if first & mask == mask {
        let mut shift = 0;
        loop {
            let (&byte, tail) = rest.split_first().ok_or(HpackError::Truncated)?;
            rest = tail;
            if shift > 28 {
                return Err(HpackError::IntegerOverflow);
            }
            value += u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
    }
    let value = usize::try_from(value).map_err(|_| HpackError::IntegerOverflow)?;
    Ok((value, rest))
}

/// A string literal (section 5.2): the plain bytes, either borrowed from `input` or decoded
/// into `scratch`, and the bytes after it.
fn read_string<'i, 's: 'a, 'a>(
    input: &'i [u8],
    scratch: &'s mut Vec<u8>,
    limit: usize,
) -> Result<(&'a [u8], &'i [u8]), HpackError>
where
    'i: 'a,
{
    let huffman = input.first().ok_or(HpackError::Truncated)? & 0x80 != 0;
    let (len, rest) = read_int(input, 7)?;
    if len > limit {
        return Err(HpackError::TooLarge);
    }
    if len > rest.len() {
        return Err(HpackError::Truncated);
    }
    let (raw, rest) = rest.split_at(len);
    if !huffman {
        return Ok((raw, rest));
    }
    scratch.clear();
    huffman::decode(raw, scratch).map_err(HpackError::Huffman)?;
    Ok((scratch.as_slice(), rest))
}
