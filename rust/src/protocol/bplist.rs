//! Minimal bplist00 encoder and decoder for AirPlay SETUP.

const MAX_OBJECTS: u64 = 4096;
const MAX_DEPTH: u32 = 16;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Text(String),
    Data(Vec<u8>),
    Array(Vec<Value>),
    Dict(Vec<(String, Value)>),
}

impl Value {
    pub fn dict<const N: usize>(entries: [(&str, Value); N]) -> Value {
        Value::Dict(entries.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn first(&self) -> Option<&Value> {
        if let Value::Array(items) = self { items.first() } else { None }
    }

    pub fn as_int(&self) -> Option<i64> {
        if let Value::Int(v) = self { Some(*v) } else { None }
    }

    pub fn keys(&self) -> Vec<&str> {
        if let Value::Dict(entries) = self { entries.iter().map(|(k, _)| k.as_str()).collect() } else { vec![] }
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::Text(v.to_owned())
    }
}
impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}
impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}

// ---------------------------------------------------------------- encode

enum Node<'a> {
    Leaf(&'a Value),
    Text(&'a str),
    Array(Vec<usize>),
    Dict(Vec<usize>),
}

/// Each object enters the table after its parent; the root is always at index 0.
fn collect<'a>(value: &'a Value, nodes: &mut Vec<Node<'a>>) -> usize {
    let index = nodes.len();
    nodes.push(Node::Leaf(value));
    match value {
        Value::Array(items) => {
            let refs = items.iter().map(|item| collect(item, nodes)).collect();
            nodes[index] = Node::Array(refs);
        }
        Value::Dict(entries) => {
            let mut refs: Vec<usize> = (nodes.len()..nodes.len() + entries.len()).collect();
            nodes.extend(entries.iter().map(|(key, _)| Node::Text(key)));
            refs.extend(entries.iter().map(|(_, item)| collect(item, nodes)).collect::<Vec<_>>());
            nodes[index] = Node::Dict(refs);
        }
        _ => {}
    }
    index
}

fn write_be(out: &mut Vec<u8>, value: u64, size: usize) {
    out.extend(&value.to_be_bytes()[8 - size..]);
}

fn write_int(out: &mut Vec<u8>, value: i64) {
    let (marker, size) = match value {
        0..=0xFF => (0x10, 1),
        0x100..=0xFFFF => (0x11, 2),
        0x1_0000..=0xFFFF_FFFF => (0x12, 4),
        _ => (0x13, 8),
    };
    out.push(marker);
    write_be(out, value as u64, size);
}

fn write_marker(out: &mut Vec<u8>, kind: u8, count: usize) {
    if count < 15 {
        out.push(kind << 4 | count as u8);
    } else {
        out.push(kind << 4 | 0xF);
        write_int(out, count as i64);
    }
}

fn write_text(out: &mut Vec<u8>, text: &str) {
    if text.is_ascii() {
        write_marker(out, 0x5, text.len());
        out.extend(text.as_bytes());
    } else {
        let units: Vec<u16> = text.encode_utf16().collect();
        write_marker(out, 0x6, units.len());
        out.extend(units.iter().flat_map(|u| u.to_be_bytes()));
    }
}

pub fn encode(root: &Value) -> Vec<u8> {
    let mut nodes = Vec::new();
    collect(root, &mut nodes);
    let ref_size = if nodes.len() < 256 { 1 } else { 2 };

    let mut out = b"bplist00".to_vec();
    let mut offsets = Vec::with_capacity(nodes.len());
    for node in &nodes {
        offsets.push(out.len());
        match node {
            Node::Text(text) => write_text(&mut out, text),
            Node::Array(refs) => {
                write_marker(&mut out, 0xA, refs.len());
                refs.iter().for_each(|&r| write_be(&mut out, r as u64, ref_size));
            }
            Node::Dict(refs) => {
                write_marker(&mut out, 0xD, refs.len() / 2);
                refs.iter().for_each(|&r| write_be(&mut out, r as u64, ref_size));
            }
            Node::Leaf(Value::Bool(v)) => out.push(if *v { 0x09 } else { 0x08 }),
            Node::Leaf(Value::Int(v)) => write_int(&mut out, *v),
            Node::Leaf(Value::Real(v)) => {
                out.push(0x23);
                out.extend(v.to_be_bytes());
            }
            Node::Leaf(Value::Text(text)) => write_text(&mut out, text),
            Node::Leaf(Value::Data(data)) => {
                write_marker(&mut out, 0x4, data.len());
                out.extend(data);
            }
            Node::Leaf(_) => out.push(0x00),
        }
    }

    let table = out.len();
    let offset_size = match table {
        0..=0xFF => 1,
        0x100..=0xFFFF => 2,
        _ => 4,
    };
    offsets.iter().for_each(|&o| write_be(&mut out, o as u64, offset_size));
    out.extend([0, 0, 0, 0, 0, 0, offset_size as u8, ref_size as u8]);
    for value in [nodes.len(), 0, table] {
        write_be(&mut out, value as u64, 8);
    }
    out
}

// ---------------------------------------------------------------- decode

type Result<T> = std::result::Result<T, &'static str>;

pub fn decode(data: &[u8]) -> Result<Value> {
    if data.len() < 40 || !data.starts_with(b"bplist00") {
        return Err("not a bplist00");
    }
    let trailer = data.len() - 32;
    let reader = Reader {
        data,
        offset_size: data[trailer + 6] as usize,
        ref_size: data[trailer + 7] as usize,
        count: read_be(data, trailer as u64 + 8, 8)?,
        table: read_be(data, trailer as u64 + 24, 8)?,
    };
    let top = read_be(data, trailer as u64 + 16, 8)?;
    let valid = (1..=8).contains(&reader.offset_size)
        && (1..=8).contains(&reader.ref_size)
        && (1..=MAX_OBJECTS).contains(&reader.count)
        && reader.table >= 8
        && reader.table <= trailer as u64
        && reader.table + reader.count * reader.offset_size as u64 <= trailer as u64;
    if !valid {
        return Err("invalid bplist trailer");
    }
    // Shared references can make a small file expand enormously; the budget bounds the total work.
    reader.object(top, 0, &mut (MAX_OBJECTS as u32 * 4))
}

fn read_be(data: &[u8], pos: u64, size: usize) -> Result<u64> {
    Ok(slice(data, pos, size as u64)?.iter().fold(0, |v, &b| v << 8 | b as u64))
}

fn slice(data: &[u8], pos: u64, length: u64) -> Result<&[u8]> {
    let end = pos.checked_add(length).ok_or("invalid bplist length")?;
    data.get(pos as usize..end as usize).ok_or("bplist is cut short")
}

struct Reader<'a> {
    data: &'a [u8],
    table: u64,
    offset_size: usize,
    ref_size: usize,
    count: u64,
}

impl Reader<'_> {
    fn object(&self, index: u64, depth: u32, budget: &mut u32) -> Result<Value> {
        if depth > MAX_DEPTH || index >= self.count || *budget == 0 {
            return Err("invalid bplist reference");
        }
        *budget -= 1;
        let pos = read_be(self.data, self.table + index * self.offset_size as u64, self.offset_size)?;
        if pos < 8 || pos >= self.table {
            return Err("invalid bplist offset");
        }
        let marker = self.data[pos as usize];
        let (kind, info) = (marker >> 4, marker & 0xF);
        let mut p = pos + 1;
        let mut count = info as u64;
        if info == 0xF && matches!(kind, 0x4..=0x7 | 0xA | 0xD) {
            let size = 1usize << (read_be(self.data, p, 1)? & 0xF);
            if size > 8 {
                return Err("invalid bplist length");
            }
            count = read_be(self.data, p + 1, size)?;
            p += 1 + size as u64;
            if count > self.data.len() as u64 {
                return Err("invalid bplist length");
            }
        }
        let child = |n: u64, budget: &mut u32| {
            self.object(read_be(self.data, p + n * self.ref_size as u64, self.ref_size)?, depth + 1, budget)
        };
        Ok(match kind {
            0x0 if info == 8 || info == 9 => Value::Bool(info == 9),
            0x1 if info <= 3 => Value::Int(read_be(self.data, p, 1 << info)? as i64),
            0x1 => return Err("integer too large"),
            0x2 if info == 2 => Value::Real(f32::from_bits(read_be(self.data, p, 4)? as u32) as f64),
            0x2 | 0x3 => Value::Real(f64::from_bits(read_be(self.data, p, 8)?)),
            0x4 => Value::Data(slice(self.data, p, count)?.to_vec()),
            0x5 | 0x7 => Value::Text(String::from_utf8_lossy(slice(self.data, p, count)?).into_owned()),
            0x6 => {
                let units: Vec<u16> =
                    slice(self.data, p, count * 2)?.as_chunks().0.iter().map(|b| u16::from_be_bytes(*b)).collect();
                Value::Text(String::from_utf16_lossy(&units))
            }
            0xA => Value::Array((0..count).map(|i| child(i, budget)).collect::<Result<_>>()?),
            0xD => {
                let mut entries = Vec::new();
                for i in 0..count {
                    if let Value::Text(key) = child(i, budget)? {
                        entries.push((key, child(count + i, budget)?));
                    }
                }
                Value::Dict(entries)
            }
            _ => Value::Null,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        Value::dict([
            ("name", "Café Speaker".into()),
            ("port", 53180.into()),
            ("large", 3_000_000_000.into()),
            ("flag", true.into()),
            ("key", Value::Data(vec![1, 2, 3])),
            ("streams", Value::Array(vec![Value::dict([("type", 96.into())])])),
        ])
    }

    #[test]
    fn round_trip() {
        assert_eq!(decode(&encode(&sample())).unwrap(), sample());
    }

    #[test]
    fn malformed_input_is_rejected() {
        assert!(decode(&[0; 64]).is_err());
        // Every single-byte corruption and truncation must end in a value or an error, never a panic.
        let good = encode(&sample());
        for i in 0..good.len() {
            let _ = decode(&good[..i]);
            for value in [0x00, 0x7F, 0xDF, 0xAF, 0xFF] {
                let mut bad = good.clone();
                bad[i] = value;
                let _ = decode(&bad);
            }
        }
    }
}
