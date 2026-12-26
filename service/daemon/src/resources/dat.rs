//! Borrowing, bounded protobuf decoding shared by imports and the resource browser.
use super::{invalid, Result, MAX};

fn varint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut n = 0u64;
    for shift in (0..70).step_by(7) {
        let b = *data
            .get(*pos)
            .ok_or_else(|| invalid("Truncated DAT file."))?;
        *pos += 1;
        if shift == 63 && b > 1 {
            return Err(invalid("Invalid DAT integer."));
        }
        n |= ((b & 127) as u64) << shift;
        if b & 128 == 0 {
            return Ok(n);
        }
    }
    Err(invalid("Invalid DAT integer."))
}
pub(crate) struct Fields<'a> {
    data: &'a [u8],
    pos: usize,
}
pub(crate) fn fields(data: &[u8]) -> Fields<'_> {
    Fields { data, pos: 0 }
}
impl<'a> Iterator for Fields<'a> {
    type Item = Result<(u64, u64, &'a [u8], u64)>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.data.len() {
            return None;
        }
        let result = (|| {
            let key = varint(self.data, &mut self.pos)?;
            let (wire, field) = (key & 7, key >> 3);
            if field == 0 || field > 0x1fff_ffff {
                return Err(invalid("Invalid DAT field."));
            }
            let mut number = 0;
            let bytes = match wire {
                0 => {
                    number = varint(self.data, &mut self.pos)?;
                    &self.data[self.pos..self.pos]
                }
                1 | 5 | 2 => {
                    let n = if wire == 2 {
                        usize::try_from(varint(self.data, &mut self.pos)?)
                            .map_err(|_| invalid("Invalid DAT length."))?
                    } else if wire == 1 {
                        8
                    } else {
                        4
                    };
                    let end = self
                        .pos
                        .checked_add(n)
                        .filter(|e| *e <= self.data.len())
                        .ok_or_else(|| invalid("Truncated DAT file."))?;
                    let bytes = &self.data[self.pos..end];
                    self.pos = end;
                    bytes
                }
                _ => return Err(invalid("Unsupported DAT wire format.")),
            };
            Ok((field, wire, bytes, number))
        })();
        if result.is_err() {
            self.pos = self.data.len();
        }
        Some(result)
    }
}

pub(crate) fn record<'a>(
    content: &'a [u8],
    kind: &str,
    check: impl Fn() -> Result<()>,
) -> Result<(&'a [u8], u64)> {
    if content.len() > 1024 * 1024 {
        return Err(invalid("DAT record exceeds 1 MiB."));
    }
    // Singular protobuf fields use their last occurrence. Validate
    // the same effective values that Xray and the browser consume,
    // without retaining a separate allocation for every record.
    let (value_field, number_field) = if kind == "geoip" { (1, 2) } else { (2, 1) };
    let mut value = &[][..];
    let mut number = 0;
    for (index, item) in fields(content).enumerate() {
        if index >= 65536 {
            return Err(invalid("DAT record has too many fields."));
        }
        if index > 0 && index.is_multiple_of(1024) {
            check()?;
        }
        let (field, wire, bytes, n) = item?;
        if field == value_field {
            if wire != 2 || (kind == "geosite" && std::str::from_utf8(bytes).is_err()) {
                return Err(invalid("Invalid DAT record value."));
            }
            value = bytes;
        } else if field == number_field {
            if wire != 0 {
                return Err(invalid("Invalid DAT record number."));
            }
            number = n;
        }
    }
    let valid = if kind == "geoip" {
        match value.len() {
            4 => number <= 32,
            16 => number <= 128,
            _ => false,
        }
    } else {
        number <= 3 && !value.is_empty()
    };

    if !valid {
        return Err(invalid("Invalid GeoIP/GeoSite DAT record."));
    }
    Ok((value, number))
}

// A group code may follow its records. Send the effective code only once
// all fields have been read, so consumers never need to buffer the records.
pub(crate) enum Item<'a> {
    Record(&'a [u8]),
    EndGroup { code: &'a str, encoded: &'a [u8] },
}
pub(crate) fn scan<'a>(
    data: &'a [u8],
    kind: &str,
    check: impl Fn() -> Result<()>,
    mut visit: impl FnMut(Item<'a>) -> Result<()>,
) -> Result<usize> {
    if data.is_empty() || data.len() > MAX {
        return Err(invalid("DAT files must be nonempty and at most 128 MiB."));
    }
    if !["geoip", "geosite"].contains(&kind) {
        return Err(invalid("Choose GeoIP or GeoSite."));
    }
    let mut groups = 0;
    for item in fields(data) {
        check()?;
        let (field, wire, entry, _) = item?;
        if field != 1 {
            continue;
        }
        if wire != 2 {
            return Err(invalid("Invalid DAT dataset."));
        }
        let mut code = None;
        for (index, item) in fields(entry).enumerate() {
            if index.is_multiple_of(1024) {
                check()?;
            }
            let (f, w, content, _) = item?;
            if f == 1 {
                code = if w == 2 && !content.is_empty() && content.len() <= 128 {
                    std::str::from_utf8(content).ok()
                } else {
                    None
                };
            }
            if f == 2 {
                if w != 2 {
                    return Err(invalid("Invalid DAT record."));
                }

                record(content, kind, &check)?;
                visit(Item::Record(content))?;
            }
        }
        let code = code.ok_or_else(|| invalid("DAT entries need a valid group name."))?;
        visit(Item::EndGroup {
            code,
            encoded: entry,
        })?;
        groups += 1;
    }
    if groups == 0 {
        return Err(invalid("The DAT file contains no groups."));
    }
    Ok(groups)
}
