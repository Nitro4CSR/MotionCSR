//! Minimal UnityFS asset-bundle reader (2026-10-01ba): LZ4/LZ4HC or uncompressed blocks,
//! SerializedFile v22 with embedded type trees.  Objects are decoded into `serde_json::Value`
//! through their type tree, mirroring `arm64_reference/baseline_review/unity_extract.py`
//! (which produced `data/out` from CarMetadata.ASTC).  Not a general Unity reader: unsupported
//! layouts are reported as errors, never guessed.

use serde_json::{Map, Number, Value};

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    big: bool,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], big: bool) -> Self {
        Self { data, pos: 0, big }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos + n > self.data.len() {
            return Err(format!(
                "read of {n} bytes at {}/{} past the end",
                self.pos,
                self.data.len()
            ));
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn arr<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let mut a: [u8; N] = self.take(N)?.try_into().unwrap();
        if self.big != cfg!(target_endian = "big") {
            a.reverse();
        }
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_ne_bytes(self.arr()?))
    }
    fn i16(&mut self) -> Result<i16, String> {
        Ok(i16::from_ne_bytes(self.arr()?))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_ne_bytes(self.arr()?))
    }
    fn i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_ne_bytes(self.arr()?))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_ne_bytes(self.arr()?))
    }
    fn i64(&mut self) -> Result<i64, String> {
        Ok(i64::from_ne_bytes(self.arr()?))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_ne_bytes(self.arr()?))
    }
    fn f64(&mut self) -> Result<f64, String> {
        Ok(f64::from_ne_bytes(self.arr()?))
    }
    fn cstr(&mut self) -> Result<String, String> {
        let rest = &self.data[self.pos..];
        let end = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or("unterminated string")?;
        let s = String::from_utf8_lossy(&rest[..end]).into_owned();
        self.pos += end + 1;
        Ok(s)
    }
    fn align(&mut self, n: usize) -> Result<(), String> {
        let pad = (n - self.pos % n) % n;
        self.take(pad).map(|_| ())
    }
}

/// LZ4 block-format decompression (LZ4 and LZ4HC share it).
pub fn lz4_block(src: &[u8], out_size: usize) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::with_capacity(out_size);
    let mut i = 0usize;
    let bad = || "corrupt LZ4 block".to_string();
    while i < src.len() {
        let token = src[i];
        i += 1;
        let mut lit = (token >> 4) as usize;
        if lit == 15 {
            loop {
                let b = *src.get(i).ok_or_else(bad)?;
                i += 1;
                lit += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        out.extend_from_slice(src.get(i..i + lit).ok_or_else(bad)?);
        i += lit;
        if i >= src.len() {
            break; // last sequence: literals only
        }
        let off = u16::from_le_bytes([
            *src.get(i).ok_or_else(bad)?,
            *src.get(i + 1).ok_or_else(bad)?,
        ]) as usize;
        i += 2;
        let mut mlen = (token & 15) as usize;
        if mlen == 15 {
            loop {
                let b = *src.get(i).ok_or_else(bad)?;
                i += 1;
                mlen += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        mlen += 4;
        if off == 0 || off > out.len() {
            return Err(bad());
        }
        let start = out.len() - off;
        for k in 0..mlen {
            let b = out[start + k];
            out.push(b);
        }
    }
    if out.len() != out_size {
        return Err(format!("LZ4 size {} != {out_size}", out.len()));
    }
    Ok(out)
}

fn decompress(data: &[u8], size: usize, kind: u32) -> Result<Vec<u8>, String> {
    match kind {
        0 => {
            if data.len() != size {
                return Err("stored block size mismatch".into());
            }
            Ok(data.to_vec())
        }
        2 | 3 => lz4_block(data, size),
        1 => Err("LZMA-compressed bundle blocks are not supported".into()),
        k => Err(format!("unsupported bundle compression {k}")),
    }
}

/// Files inside a UnityFS bundle: (name, bytes).
pub fn bundle_files(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut r = Reader::new(bytes, true);
    if r.cstr()? != "UnityFS" {
        return Err("not a UnityFS bundle".into());
    }
    let version = r.u32()?;
    r.cstr()?;
    r.cstr()?;
    let total = r.u64()?;
    let packed = r.u32()? as usize;
    let unpacked = r.u32()? as usize;
    let flags = r.u32()?;
    if total as usize != bytes.len() || !(6..=8).contains(&version) {
        return Err(format!(
            "unsupported UnityFS header (version {version}, size {total} vs {})",
            bytes.len()
        ));
    }
    if version >= 7 {
        r.align(16)?;
    }
    let info_raw = if flags & 0x80 != 0 {
        let start = bytes
            .len()
            .checked_sub(packed)
            .ok_or("bad block info size")?;
        &bytes[start..]
    } else {
        r.take(packed)?
    };
    let info = decompress(info_raw, unpacked, flags & 63)?;
    let mut ir = Reader::new(&info, true);
    ir.take(16)?;
    let nblocks = ir.u32()? as usize;
    let mut blocks = Vec::with_capacity(nblocks);
    for _ in 0..nblocks {
        blocks.push((ir.u32()? as usize, ir.u32()? as usize, ir.u16()? as u32));
    }
    let nnodes = ir.u32()? as usize;
    let mut nodes = Vec::with_capacity(nnodes);
    for _ in 0..nnodes {
        let off = ir.u64()? as usize;
        let size = ir.u64()? as usize;
        let _flags = ir.u32()?;
        let name = ir.cstr()?;
        nodes.push((off, size, name));
    }
    if flags & 0x200 != 0 {
        r.align(16)?;
    }
    let mut payload = Vec::new();
    for (u, p, f) in blocks {
        payload.extend(decompress(r.take(p)?, u, f & 63)?);
    }
    nodes
        .into_iter()
        .map(|(o, n, name)| {
            payload
                .get(o..o + n)
                .map(|b| (name, b.to_vec()))
                .ok_or_else(|| "bundle node outside the payload".to_string())
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------
// Type trees

struct Node {
    level: u8,
    typ: String,
    name: String,
    size: i32,
    flags: u32,
    children: Vec<usize>,
}

const COMMON: &[(u32, &str)] = &[
    (0, "AABB"),
    (5, "AnimationClip"),
    (19, "AnimationCurve"),
    (34, "AnimationState"),
    (49, "Array"),
    (55, "Base"),
    (60, "BitField"),
    (69, "bitset"),
    (76, "bool"),
    (81, "char"),
    (86, "ColorRGBA"),
    (96, "Component"),
    (106, "data"),
    (111, "deque"),
    (117, "double"),
    (124, "dynamic_array"),
    (138, "FastPropertyName"),
    (155, "first"),
    (161, "float"),
    (167, "Font"),
    (172, "GameObject"),
    (183, "Generic Mono"),
    (196, "GradientNEW"),
    (208, "GUID"),
    (213, "GUIStyle"),
    (222, "int"),
    (226, "list"),
    (231, "long long"),
    (241, "map"),
    (245, "Matrix4x4f"),
    (256, "MdFour"),
    (263, "MonoBehaviour"),
    (277, "MonoScript"),
    (288, "m_ByteSize"),
    (299, "m_Curve"),
    (307, "m_EditorClassIdentifier"),
    (331, "m_EditorHideFlags"),
    (349, "m_Enabled"),
    (359, "m_ExtensionPtr"),
    (374, "m_GameObject"),
    (387, "m_Index"),
    (395, "m_IsArray"),
    (405, "m_IsStatic"),
    (416, "m_MetaFlag"),
    (427, "m_Name"),
    (434, "m_ObjectHideFlags"),
    (452, "m_PrefabInternal"),
    (469, "m_PrefabParentObject"),
    (490, "m_Script"),
    (499, "m_StaticEditorFlags"),
    (519, "m_Type"),
    (526, "m_Version"),
    (536, "Object"),
    (543, "pair"),
    (548, "PPtr<Component>"),
    (564, "PPtr<GameObject>"),
    (581, "PPtr<Material>"),
    (598, "PPtr<MonoBehaviour>"),
    (618, "PPtr<MonoScript>"),
    (635, "PPtr<Object>"),
    (648, "PPtr<Prefab>"),
    (661, "PPtr<Sprite>"),
    (676, "PPtr<TextAsset>"),
    (693, "PPtr<Texture>"),
    (709, "PPtr<Texture2D>"),
    (727, "PPtr<Transform>"),
    (745, "Prefab"),
    (752, "Quaternionf"),
    (764, "Rectf"),
    (770, "RectInt"),
    (778, "second"),
    (785, "set"),
    (789, "short"),
    (795, "size"),
    (800, "SInt16"),
    (807, "SInt32"),
    (814, "SInt64"),
    (821, "SInt8"),
    (827, "staticvector"),
    (840, "string"),
    (847, "TextAsset"),
    (857, "TextMesh"),
    (866, "Texture"),
    (874, "Texture2D"),
    (884, "Transform"),
    (894, "TypelessData"),
    (907, "UInt16"),
    (914, "UInt32"),
    (921, "UInt64"),
    (928, "UInt8"),
    (934, "unsigned int"),
    (947, "unsigned long long"),
    (966, "unsigned short"),
    (981, "vector"),
    (988, "Vector2f"),
    (997, "Vector3f"),
    (1006, "Vector4f"),
    (1015, "m_ScriptingClassIdentifier"),
    (1042, "Gradient"),
    (1051, "Type*"),
    (1057, "int2_storage"),
    (1070, "int3_storage"),
    (1083, "BoundsInt"),
    (1093, "m_CorrespondingSourceObject"),
    (1121, "m_PrefabInstance"),
    (1138, "m_PrefabAsset"),
    (1152, "FileSize"),
    (1161, "Hash128"),
];

fn read_tree(r: &mut Reader) -> Result<Vec<Node>, String> {
    let count = r.i32()? as usize;
    let len = r.i32()? as usize;
    let mut raw = Vec::with_capacity(count);
    for _ in 0..count {
        let _version = r.u16()?;
        let level = r.u8()?;
        let _tflags = r.u8()?;
        let typ = r.u32()?;
        let name = r.u32()?;
        let size = r.i32()?;
        let _index = r.i32()?;
        let flags = r.u32()?;
        let _ref_hash = r.u64()?;
        raw.push((level, typ, name, size, flags));
    }
    let strings = r.take(len)?;
    let string = |off: u32| -> String {
        if off & 0x8000_0000 != 0 {
            let o = off & 0x7fff_ffff;
            COMMON
                .iter()
                .find(|(k, _)| *k == o)
                .map_or_else(|| format!("common_{o}"), |(_, s)| s.to_string())
        } else {
            let s = &strings[(off as usize).min(strings.len())..];
            let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
            String::from_utf8_lossy(&s[..end]).into_owned()
        }
    };
    let mut nodes: Vec<Node> = raw
        .into_iter()
        .map(|(level, t, n, size, flags)| Node {
            level,
            typ: string(t),
            name: string(n),
            size,
            flags,
            children: Vec::new(),
        })
        .collect();
    let mut stack: Vec<usize> = Vec::new();
    for i in 0..nodes.len() {
        while let Some(&top) = stack.last() {
            if nodes[top].level >= nodes[i].level {
                stack.pop();
            } else {
                break;
            }
        }
        if let Some(&parent) = stack.last() {
            nodes[parent].children.push(i);
        }
        stack.push(i);
    }
    Ok(nodes)
}

fn num_f(x: f64) -> Value {
    Number::from_f64(x).map_or(Value::Null, Value::Number)
}

fn read_value(r: &mut Reader, nodes: &[Node], i: usize) -> Result<Value, String> {
    let n = &nodes[i];
    let v = match n.typ.as_str() {
        "bool" => Value::Bool(r.u8()? != 0),
        "char" | "UInt8" => Value::from(r.u8()?),
        "SInt8" => Value::from(r.u8()? as i8),
        "short" | "SInt16" => Value::from(r.i16()?),
        "UInt16" | "unsigned short" => Value::from(r.u16()?),
        "int" | "SInt32" => Value::from(r.i32()?),
        "unsigned int" | "UInt32" => Value::from(r.u32()?),
        "long long" | "SInt64" => Value::from(r.i64()?),
        "UInt64" | "unsigned long long" => Value::from(r.u64()?),
        "float" => num_f(r.f32()? as f64),
        "double" => num_f(r.f64()?),
        "string" => {
            let len = r.i32()?;
            if len < 0 {
                return Err("negative string length".into());
            }
            let s = String::from_utf8_lossy(r.take(len as usize)?).into_owned();
            r.align(4)?;
            Value::String(s)
        }
        "TypelessData" => {
            let len = r.i32()?;
            if len < 0 {
                return Err("negative data length".into());
            }
            r.take(len as usize)?;
            r.align(4)?;
            Value::Null
        }
        "Array" => {
            let len = r.i32()?;
            if !(0..=10_000_000).contains(&len) {
                return Err("invalid array length".into());
            }
            let elem = *n.children.get(1).ok_or("array without element type")?;
            let mut out = Vec::with_capacity(len as usize);
            for _ in 0..len {
                out.push(read_value(r, nodes, elem)?);
            }
            Value::Array(out)
        }
        _ if n.children.len() == 1 && nodes[n.children[0]].typ == "Array" => {
            read_value(r, nodes, n.children[0])?
        }
        _ if !n.children.is_empty() => {
            let mut m = Map::new();
            for &c in &n.children {
                m.insert(nodes[c].name.clone(), read_value(r, nodes, c)?);
            }
            Value::Object(m)
        }
        _ if n.size == 0 => Value::Null,
        t => {
            return Err(format!(
                "unsupported type-tree node {t} {} (size {})",
                n.name, n.size
            ));
        }
    };
    if n.flags & 0x4000 != 0 {
        r.align(4)?;
    }
    Ok(v)
}

/// Objects of one SerializedFile: (path id, class id, decoded value).
pub fn serialized_objects(blob: &[u8]) -> Result<Vec<(i64, i32, Value)>, String> {
    let mut r = Reader::new(blob, true);
    let _msize = r.u32()?;
    let _size = r.u32()?;
    let version = r.u32()?;
    let _offset = r.u32()?;
    if version != 22 {
        return Err(format!("unsupported serialized-file version {version}"));
    }
    let endian = r.u8()?;
    r.take(3)?;
    let _msize = r.u32()?;
    let size = r.u64()? as usize;
    let offset = r.u64()? as usize;
    r.u64()?;
    if size != blob.len() {
        return Err("serialized file size mismatch".into());
    }
    r.big = endian != 0;
    r.cstr()?;
    r.i32()?;
    let has_tree = r.u8()? != 0;
    if !has_tree {
        return Err("serialized file has no type trees".into());
    }
    let ntypes = r.i32()?;
    let mut types = Vec::new();
    for _ in 0..ntypes {
        let cls = r.i32()?;
        let _stripped = r.u8()?;
        let _script = r.i16()?;
        if cls == 114 {
            r.take(16)?;
        }
        r.take(16)?;
        let tree = read_tree(&mut r)?;
        let ndeps = r.i32()?;
        for _ in 0..ndeps {
            r.i32()?;
        }
        types.push((cls, tree));
    }
    let nobj = r.i32()?;
    let mut table = Vec::new();
    for _ in 0..nobj {
        r.align(4)?;
        let pid = r.i64()?;
        let start = r.u64()? as usize;
        let len = r.u32()? as usize;
        let tid = r.i32()? as usize;
        table.push((pid, start, len, tid));
    }
    let mut out = Vec::with_capacity(table.len());
    for (pid, start, len, tid) in table {
        let (cls, tree) = types.get(tid).ok_or("object type index out of range")?;
        let raw = blob
            .get(offset + start..offset + start + len)
            .ok_or("object outside the file")?;
        let mut rr = Reader::new(raw, r.big);
        let v = read_value(&mut rr, tree, 0)?;
        if rr.pos != len {
            return Err(format!(
                "object {pid} class {cls}: consumed {}/{len} bytes",
                rr.pos
            ));
        }
        out.push((pid, *cls, v));
    }
    Ok(out)
}

/// Every object of every serialized file in a bundle (resource files skipped).
pub fn bundle_objects(bytes: &[u8]) -> Result<Vec<(i64, i32, Value)>, String> {
    let mut out = Vec::new();
    for (name, blob) in bundle_files(bytes)? {
        if name.ends_with(".resS") || name.ends_with(".resource") {
            continue;
        }
        out.extend(serialized_objects(&blob)?);
    }
    Ok(out)
}
