//! Export a fresh, single-page document. Never append to the source PDF:
//! incremental revisions and shared page trees can expose unrelated pages.
use hayro::hayro_syntax::{
    content::UntypedIter,
    object::{Array, Dict, MaybeRef, Name, ObjRef, Object, Rect, Stream},
    page::{Page, Rotation},
};
use pdf_writer::{Name as Key, Obj, Pdf, Ref, Str};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const LIMIT: usize = 10 * 1024 * 1024;
const MAX_OBJECTS: usize = 8192;
const MAX_DEPTH: usize = 48;

#[derive(Default)]
struct CopyGraph {
    ids: HashMap<ObjRef, Ref>,
    pending: Vec<(ObjRef, Ref)>,
    remaining: usize,
    allocated: i32,
}

fn rect(r: Rect) -> pdf_writer::Rect {
    pdf_writer::Rect::new(r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32)
}

pub(super) fn single_page(page: &Page<'_>) -> Option<Vec<u8>> {
    let mut pdf = Pdf::new();
    let mut copy = CopyGraph {
        remaining: LIMIT,
        ..Default::default()
    };
    let root = Ref::new(1);
    let pages = Ref::new(2);
    let leaf = Ref::new(3);
    pdf.catalog(root).pages(pages);
    pdf.pages(pages).kids([leaf]).count(1);
    let raw = page.raw();
    let mut annotation_ids = Vec::new();
    let mut page_names = ResourceNames::default();
    if let Some(annotations) = raw.get::<Array<'_>>(b"Annots") {
        for annot in annotations.iter::<Dict<'_>>() {
            // Export visible appearance and geometry only. Do not follow page
            // links, replies, form fields, author names, actions or files.
            if annot.get::<u32>(b"F").unwrap_or_default() & (2 | 32) != 0 {
                continue;
            }
            let Some(kind) = annot.get::<Name<'_>>(b"Subtype") else {
                continue;
            };
            let appearance = annot.get::<Dict<'_>>(b"AP");
            let normal = appearance.as_ref().and_then(|ap| ap.get_raw(b"N"));
            if let Some(form) = appearance.and_then(|ap| ap.get::<Stream<'_>>(b"N"))
                && !form.dict().contains_key(b"Resources")
            {
                page_names.scan(&form.decoded().ok()?)?;
            }
            if normal.is_none()
                && !matches!(
                    kind.as_ref(),
                    b"Highlight" | b"Underline" | b"StrikeOut" | b"Squiggly"
                )
            {
                continue;
            }
            let id = copy.allocate()?;
            annotation_ids.push(id);
            let mut a = pdf.indirect(id).dict();
            a.pair(Key(b"Type"), Key(b"Annot"))
                .pair(Key(b"Subtype"), Key(&kind))
                .pair(Key(b"P"), leaf);
            for k in [
                b"Rect".as_slice(),
                b"F",
                b"QuadPoints",
                b"C",
                b"CA",
                b"BM",
                b"AS",
                b"Border",
                b"BS",
            ] {
                if let Some(value) = annot.get_raw(k) {
                    copy.value(a.insert(Key(k)), value, 0)?;
                }
            }
            if let Some(normal) = normal {
                copy.value(a.insert(Key(b"AP")).dict().insert(Key(b"N")), normal, 0)?;
            }
        }
    }
    {
        let mut out = pdf.page(leaf);
        out.parent(pages)
            .media_box(rect(page.media_box()))
            .crop_box(rect(page.crop_box()));
        out.rotate(match page.rotation() {
            Rotation::None => 0,
            Rotation::Horizontal => 90,
            Rotation::Flipped => 180,
            Rotation::FlippedHorizontal => 270,
        });
        for key in [b"Contents".as_slice(), b"Group", b"UserUnit"] {
            if let Some(value) = raw.get_raw(key) {
                copy.value(out.insert(Key(key)), value, 0)?;
            }
        }
        let mut parent = raw.clone();
        for _ in 0..MAX_DEPTH {
            if let Some(resources) = parent.get::<Dict<'_>>(b"Resources") {
                let content = if raw.contains_key(b"Contents") {
                    page.page_stream()?
                } else {
                    &[]
                };
                page_names.scan(content)?;
                copy.resources(&mut out.resources(), &resources, page_names, 0)?;
                break;
            }
            let Some(next) = parent.get::<Dict<'_>>(b"Parent") else {
                break;
            };
            parent = next;
        }
        if !annotation_ids.is_empty() {
            out.insert(Key(b"Annots")).array().items(annotation_ids);
        }
    }
    while let Some((old, new)) = copy.pending.pop() {
        let value = page.xref().get::<Object<'_>>(old.into())?;
        if let Object::Stream(stream) = value {
            let bytes = stream.raw_data();
            copy.charge(bytes.len())?;
            let mut out = pdf.stream(new, &bytes);
            let dict = stream.dict();
            copy.entries(&mut out, dict, 0)?;
            if let Some(resources) = dict.get::<Dict<'_>>(b"Resources") {
                let mut names = ResourceNames::default();
                names.scan(&stream.decoded().ok()?)?;
                copy.resources(
                    &mut out.insert(Key(b"Resources")).dict(),
                    &resources,
                    names,
                    0,
                )?;
            }
        } else {
            copy.object(pdf.indirect(new), value, 0)?;
        }
        if pdf.len() > LIMIT {
            return None;
        }
    }
    let bytes = pdf.finish();
    (bytes.len() <= LIMIT).then_some(bytes)
}

impl CopyGraph {
    fn allocate(&mut self) -> Option<Ref> {
        self.allocated += 1;
        (self.allocated <= MAX_OBJECTS as i32).then(|| Ref::new(3 + self.allocated))
    }

    fn charge(&mut self, n: usize) -> Option<()> {
        self.remaining = self.remaining.checked_sub(n)?;
        Some(())
    }

    fn resources(
        &mut self,
        out: &mut pdf_writer::Dict<'_>,
        src: &Dict<'_>,
        mut used: ResourceNames,
        depth: usize,
    ) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        // Older forms without their own resources resolve names against the
        // caller. Visit each one once, including circular form references.
        if let Some(forms) = src.get::<Dict<'_>>(b"XObject") {
            while let Some(name) = used.forms.pop() {
                if let Some(form) = forms.get::<Stream<'_>>(&name)
                    && form
                        .dict()
                        .get::<Name<'_>>(b"Subtype")
                        .is_some_and(|n| n.as_ref() == b"Form")
                    && !form.dict().contains_key(b"Resources")
                {
                    used.scan(&form.decoded().ok()?)?;
                }
            }
        }
        if src.contains_key(b"ColorSpace") {
            for key in [b"DefaultRGB".as_slice(), b"DefaultCMYK", b"DefaultGray"] {
                used.insert(b"ColorSpace", key)?;
            }
        }
        for (kind, names) in used.groups {
            let Some(group) = src.get::<Dict<'_>>(kind) else {
                continue;
            };
            let mut target = out.insert(Key(kind)).dict();
            for name in names {
                if let Some(value) = group.get_raw(&name) {
                    self.charge(name.len() + 8)?;
                    self.value(target.insert(Key(&name)), value, depth + 1)?;
                }
            }
        }
        Some(())
    }

    fn value(&mut self, out: Obj<'_>, value: MaybeRef<Object<'_>>, depth: usize) -> Option<()> {
        self.charge(8)?;
        if depth > MAX_DEPTH {
            return None;
        }
        match value {
            MaybeRef::Ref(old) => {
                let id = if let Some(id) = self.ids.get(&old) {
                    *id
                } else {
                    let id = self.allocate()?;
                    self.ids.insert(old, id);
                    self.pending.push((old, id));
                    id
                };
                out.primitive(id);
            }
            MaybeRef::NotRef(obj) => self.object(out, obj, depth)?,
        }
        Some(())
    }

    fn object(&mut self, out: Obj<'_>, obj: Object<'_>, depth: usize) -> Option<()> {
        match obj {
            Object::Null(_) => out.primitive(pdf_writer::Null),
            Object::Boolean(value) => out.primitive(value),
            Object::Number(n) => {
                let number = n.as_f64();
                if !n.as_f32().is_finite() {
                    return None;
                }
                if number == number as i32 as f64 {
                    out.primitive(number as i32)
                } else {
                    out.primitive(n.as_f32())
                }
            }
            Object::Name(name) => {
                self.charge(name.len())?;
                out.primitive(Key(&name))
            }
            Object::String(s) => {
                self.charge(s.as_bytes().len())?;
                out.primitive(Str(s.as_bytes()))
            }
            Object::Array(arr) => {
                let mut target = out.array();
                for item in arr.raw_iter() {
                    self.value(target.push(), item, depth + 1)?;
                }
            }
            Object::Dict(dict) => self.entries(&mut out.dict(), &dict, depth)?,
            Object::Stream(_) => return None,
        }
        Some(())
    }

    fn entries(
        &mut self,
        out: &mut pdf_writer::Dict<'_>,
        dict: &Dict<'_>,
        depth: usize,
    ) -> Option<()> {
        if dict.get::<Name<'_>>(b"Type").is_some_and(|t| {
            matches!(
                t.as_ref(),
                b"Page"
                    | b"Pages"
                    | b"Catalog"
                    | b"Filespec"
                    | b"EmbeddedFile"
                    | b"Action"
                    | b"Annot"
                    | b"XRef"
                    | b"ObjStm"
            )
        }) {
            return None;
        }
        // Type 3 glyph programs may use images or other font resources.
        if let Some(glyphs) = dict.get::<Dict<'_>>(b"CharProcs")
            && let Some(resources) = dict.get::<Dict<'_>>(b"Resources")
        {
            let mut names = ResourceNames::default();
            for name in glyphs.keys() {
                let program = glyphs.get::<Stream<'_>>(&name)?;
                if !program.dict().contains_key(b"Resources") {
                    names.scan(&program.decoded().ok()?)?;
                }
            }
            self.resources(
                &mut out.insert(Key(b"Resources")).dict(),
                &resources,
                names,
                depth + 1,
            )?;
        }
        for key in dict.keys() {
            if matches!(
                key.as_ref(),
                b"Length"
                    | b"Resources"
                    | b"Parent"
                    | b"Metadata"
                    | b"PieceInfo"
                    | b"AA"
                    | b"OpenAction"
                    | b"JS"
                    | b"AF"
                    | b"EF"
                    | b"Ref"
                    | b"Names"
                    | b"Dest"
                    | b"Annots"
                    | b"Kids"
                    | b"StructParent"
                    | b"StructParents"
                    | b"OPI"
                    | b"Thumb"
            ) {
                continue;
            }
            self.charge(key.len() + 4)?;
            self.value(out.insert(Key(&key)), dict.get_raw(&key)?, depth + 1)?;
        }
        Some(())
    }
}

// Dictionaries may be shared across the book. Only follow names used in
// this scope, keeping font, image and other namespaces separate.
#[derive(Default)]
struct ResourceNames {
    groups: BTreeMap<&'static [u8], BTreeSet<Vec<u8>>>,
    forms: Vec<Vec<u8>>,
    scanned: usize,
}

impl ResourceNames {
    fn insert(&mut self, kind: &'static [u8], name: &[u8]) -> Option<()> {
        let group = self.groups.entry(kind).or_default();
        if group.insert(name.to_vec()) && kind == b"XObject" {
            self.forms.push(name.to_vec());
        }
        (group.len() <= MAX_OBJECTS).then_some(())
    }

    fn scan(&mut self, content: &[u8]) -> Option<()> {
        self.scanned = self.scanned.checked_add(content.len())?;
        if self.scanned > LIMIT {
            return None;
        }
        let mut ops = UntypedIter::new(content);
        while let Some(op) = ops.next() {
            let kind = match &**op.operator {
                b"Tf" => b"Font".as_slice(),
                b"Do" => b"XObject",
                b"gs" => b"ExtGState",
                b"scn" | b"SCN" => b"Pattern",
                b"cs" | b"CS" => b"ColorSpace",
                b"sh" => b"Shading",
                b"BDC" | b"DP" => b"Properties",
                b"BI" => {
                    if let Some(Object::Stream(image)) = op.operands().next()
                        && let Some(name) = image
                            .dict()
                            .get::<Name<'_>>(b"ColorSpace")
                            .or_else(|| image.dict().get(b"CS"))
                    {
                        self.insert(b"ColorSpace", &name)?;
                    }
                    continue;
                }
                _ => continue,
            };
            for item in op.operands() {
                if let Object::Name(name) = item {
                    self.insert(kind, name)?;
                }
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::{PdfPublication, open};
    use rebook_publication::BookSource;

    fn sample(isolated: Option<bool>) -> PdfPublication {
        let mut doc = Pdf::new();
        let id = Ref::new;
        doc.catalog(id(1)).pages(id(2));
        {
            let mut tree = doc.pages(id(2));
            tree.count(2)
                .kids([id(3), id(4)])
                .media_box(pdf_writer::Rect::new(0., 0., 120., 60.));
            let mut resources = tree.insert(Key(b"Resources")).dict();
            resources
                .insert(Key(b"Font"))
                .dict()
                .pair(Key(b"F1"), id(5));
            // A resource shared by both pages but used only by the first.
            resources
                .insert(Key(b"XObject"))
                .dict()
                .pair(Key(b"F1"), id(10));
        }
        doc.page(id(3)).parent(id(2)).contents(id(6));
        doc.page(id(4))
            .parent(id(2))
            .contents(id(7))
            .annotations([id(8)]);
        doc.indirect(id(5))
            .dict()
            .pair(Key(b"Type"), Key(b"Font"))
            .pair(Key(b"Subtype"), Key(b"Type1"))
            .pair(Key(b"BaseFont"), Key(b"Helvetica"));
        doc.stream(id(6), b"% excluded page\n/F1 Do");
        doc.stream(id(7), b"BT /F1 20 Tf 10 22 Td (Hello PDF) Tj ET");
        {
            let mut a = doc.indirect(id(8)).dict();
            a.pair(Key(b"Type"), Key(b"Annot"))
                .pair(Key(b"Subtype"), Key(b"Highlight"))
                .pair(Key(b"P"), id(4))
                .pair(Key(b"Rect"), pdf_writer::Rect::new(0., 10., 120., 50.))
                .pair(Key(b"T"), Str(b"excluded author"))
                .pair(Key(b"Contents"), Str(b"excluded note"));
            a.insert(Key(b"A"))
                .dict()
                .pair(Key(b"URI"), Str(b"excluded link"));
            a.insert(Key(b"AP")).dict().pair(Key(b"N"), id(9));
        }
        {
            let mut ap = doc.stream(id(9), b"/H gs 1 1 0.5 rg 0 0 120 40 re f");
            ap.pair(Key(b"Subtype"), Key(b"Form"))
                .pair(Key(b"BBox"), pdf_writer::Rect::new(0., 0., 120., 40.));
            ap.insert(Key(b"Resources"))
                .dict()
                .insert(Key(b"ExtGState"))
                .dict()
                .insert(Key(b"H"))
                .dict()
                .pair(Key(b"BM"), Key(b"Multiply"));
            let mut group = ap.insert(Key(b"Group")).dict();
            group.pair(Key(b"S"), Key(b"Transparency"));
            if let Some(i) = isolated {
                group.pair(Key(b"I"), i);
            }
        }
        doc.stream(id(10), b"excluded image")
            .pair(Key(b"Subtype"), Key(b"Image"));
        open(doc.finish(), "test.pdf").unwrap()
    }

    #[test]
    fn multiply_highlight_preserves_text_in_page_and_zoom_unless_isolated() {
        for isolated in [None, Some(false), Some(true)] {
            let src = sample(isolated);
            let base = src.page_raster(1).unwrap();
            let zoom = src
                .fixed_page_region(1, [0., 0.25, 1., 0.5], [480, 120])
                .unwrap()
                .unwrap();
            for raster in [&base, &zoom] {
                let pixels = raster.pixels.chunks_exact(4);
                assert!(
                    pixels
                        .clone()
                        .any(|p| p[0] > 245 && p[1] > 245 && p[2] < 150)
                );
                let dark = pixels.filter(|p| p[0] < 50 && p[3] > 240).count();
                assert_eq!(dark > 100, isolated != Some(true), "{isolated:?} {dark}");
            }
        }
    }

    #[test]
    fn feedback_reopens_with_only_the_selected_page_its_font_and_highlight() {
        let src = sample(None);
        assert!(src.pdf_feedback_page(2).is_none());
        let bytes = src.pdf_feedback_page(1).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("excluded"));
        let exported = open(bytes, "report.pdf").unwrap();
        assert_eq!(exported.page_count, 1);
        let page = &exported.pdf.pages()[0];
        let annotations = page.raw().get::<Array<'_>>(b"Annots").unwrap();
        assert!(matches!(
            annotations.raw_iter().next(),
            Some(MaybeRef::Ref(_))
        ));
        assert_eq!(annotations.iter::<Dict<'_>>().count(), 1);
        assert!(
            exported
                .page_text_layer(0)
                .unwrap()
                .text
                .contains("Hello PDF")
        );
        assert_eq!(
            src.page_raster(1).unwrap().pixels,
            exported.page_raster(0).unwrap().pixels
        );
    }
}
