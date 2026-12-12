//! Decoder for fixture-only anonymous little-endian CSR records.

use structure_primal::{Kind, Model, Row};

const MAGIC: &[u8] = b"SPMOD1\0\0";

struct Decoder<'a> {
    bytes: &'a [u8],
}

impl Decoder<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let (prefix, rest) = self
            .bytes
            .split_first_chunk::<N>()
            .ok_or("truncated anonymous CSR record")?;
        self.bytes = rest;
        Ok(*prefix)
    }

    fn byte(&mut self) -> Result<u8, String> {
        Ok(self.take::<1>()?[0])
    }

    fn count(&mut self) -> Result<usize, String> {
        Ok(u32::from_le_bytes(self.take()?) as usize)
    }

    fn number(&mut self) -> Result<f64, String> {
        Ok(f64::from_le_bytes(self.take()?))
    }

    fn numbers(&mut self, count: usize) -> Result<Vec<f64>, String> {
        (0..count).map(|_| self.number()).collect()
    }
}

/// The byte stream contains only dimensions, sense, offset, and numeric model
/// arrays. Trailing fields, including any external metadata, are rejected.
pub fn decode(payload: &[u8]) -> Result<Model, String> {
    let body = payload
        .strip_prefix(MAGIC)
        .ok_or("invalid anonymous CSR signature")?;
    let mut decoder = Decoder { bytes: body };
    let column_count = decoder.count()?;
    let row_count = decoder.count()?;
    let maximize = match decoder.byte()? {
        0 => false,
        1 => true,
        _ => return Err("invalid objective sense".into()),
    };
    let offset = decoder.number()?;
    let array_bytes = column_count
        .checked_mul(25)
        .and_then(|columns| row_count.checked_mul(20)?.checked_add(columns))
        .and_then(|arrays| arrays.checked_add(4))
        .ok_or("anonymous CSR counts overflow")?;
    if decoder.bytes.len() < array_bytes {
        return Err("truncated anonymous CSR arrays".into());
    }
    let kinds = (0..column_count)
        .map(|_| match decoder.byte()? {
            0 => Ok(Kind::Binary),
            1 => Ok(Kind::Integer),
            2 => Ok(Kind::Continuous),
            _ => Err("invalid column kind".into()),
        })
        .collect::<Result<Vec<_>, String>>()?;
    let lower = decoder.numbers(column_count)?;
    let upper = decoder.numbers(column_count)?;
    let costs = decoder.numbers(column_count)?;
    let row_lower = decoder.numbers(row_count)?;
    let row_upper = decoder.numbers(row_count)?;
    let pointers = (0..=row_count)
        .map(|_| decoder.count())
        .collect::<Result<Vec<_>, _>>()?;
    if pointers[0] != 0 || !pointers.is_sorted() {
        return Err("invalid CSR row pointers".into());
    }
    let nonzeros = pointers[row_count];
    if nonzeros.checked_mul(12) != Some(decoder.bytes.len()) {
        return Err("invalid CSR payload size or trailing metadata".into());
    }
    let indices = (0..nonzeros)
        .map(|_| decoder.count())
        .collect::<Result<Vec<_>, _>>()?;
    if indices.iter().any(|&col| col >= column_count) {
        return Err("invalid CSR column index".into());
    }
    let mut rows = Vec::with_capacity(row_count);
    for (row, range) in pointers.windows(2).enumerate() {
        let terms = indices[range[0]..range[1]]
            .iter()
            .map(|&col| Ok((col, decoder.number()?)))
            .collect::<Result<Vec<_>, String>>()?;
        rows.push(Row {
            lo: row_lower[row],
            hi: row_upper[row],
            terms,
        });
    }
    Ok(Model {
        kinds,
        lower,
        upper,
        costs,
        rows,
        maximize,
        offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.push(1);
        bytes.extend(13.0f64.to_le_bytes());
        bytes.push(0);
        for value in [0.0, 1.0, -3.0, f64::NEG_INFINITY, 2.0] {
            bytes.extend(value.to_le_bytes());
        }
        for value in [0u32, 1, 0] {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(2.0f64.to_le_bytes());
        bytes
    }

    #[test]
    fn reads_array_values_in_original_order() {
        let model = decode(&payload()).unwrap();
        assert_eq!(model.kinds.len(), 1);
        assert!(matches!(model.kinds[0], Kind::Binary));
        assert_eq!(model.lower, vec![0.0]);
        assert_eq!(model.upper, vec![1.0]);
        assert_eq!(model.costs, vec![-3.0]);
        assert!(model.maximize);
        assert_eq!(model.offset, 13.0);
        assert_eq!(model.rows[0].lo, f64::NEG_INFINITY);
        assert_eq!(model.rows[0].hi, 2.0);
        assert_eq!(model.rows[0].terms, vec![(0, 2.0)]);
    }

    #[test]
    fn rejects_names_and_route_witnesses_at_the_boundary() {
        for extra in [b"column_names=x_0_1".as_slice(), b"route_witness=[0,1,0]"] {
            let mut input = payload();
            input.extend(extra);
            let Err(error) = decode(&input) else {
                panic!("accepted extra model metadata");
            };
            assert!(error.contains("trailing metadata"));
        }
    }

    #[test]
    fn rejects_invalid_offsets_indices_and_truncation() {
        let original = payload();
        for size in 0..original.len() {
            assert!(decode(&original[..size]).is_err());
        }
        let mut bad = original.clone();
        let first_pointer = original.len() - 20;
        bad[first_pointer] = 2;
        assert!(decode(&bad).is_err());
        let mut bad = original;
        bad[first_pointer + 8] = 1;
        assert!(decode(&bad).is_err());
    }
}
