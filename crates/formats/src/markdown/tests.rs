use super::*;
use crate::{BookFormat, open_bytes, zip_tests::zip_entries};
use rebook_publication::{Block, Inline, PublicationUrl, Section, TextBlockKind};

fn inlines(section: &Section) -> impl Iterator<Item = &Inline> {
    section
        .blocks
        .iter()
        .flat_map(Block::text_blocks)
        .flat_map(|b| &b.content)
}
fn prose(section: &Section) -> String {
    inlines(section)
        .filter_map(|i| {
            if let Inline::Text(t) = i {
                Some(t.text.as_str())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn markdown_hierarchy_anchors_and_notes_survive_section_splits() {
    let md = r#"---
title: Book
authors:
  - Alice
  - Bob
lang: zh-CN
---
Book
====

## 第一节

[下一节](#第二节) 文字[^a]。[参考][ref]

### 小节

#### 子节

## 第二节

参考资料。

### 小节

[^a]: 跨章节脚注。

[ref]: #第一节
"#;
    let opened = open_bytes(md.as_bytes(), "test.MARKDOWN").unwrap();
    let book = opened.book();
    assert_eq!(book.metadata.title, "Book");
    assert_eq!(book.metadata.authors, ["Alice", "Bob"]);
    assert_eq!(book.metadata.languages, ["zh-CN"]);
    assert_eq!(book.sections.len(), 2);
    assert_eq!(book.table_of_contents.len(), 2);
    assert_eq!(
        book.table_of_contents[0].children[0].children[0].label,
        "子节"
    );
    assert_eq!(
        book.table_of_contents[1].children[0]
            .href
            .as_ref()
            .unwrap()
            .fragment(),
        Some("小节-1")
    );
    let first = opened.source().parse_section(0).unwrap();
    let second = opened.source().parse_section(1).unwrap();
    let links: Vec<_> = inlines(&first)
        .filter_map(|i| match i {
            Inline::Text(t) => t.link.as_ref(),
            _ => None,
        })
        .collect();
    assert!(
        links
            .iter()
            .any(|l| l.path() == second.href.path() && l.fragment() == Some("第二节")),
        "{links:?}"
    );
    assert!(
        links
            .iter()
            .any(|l| l.path() == second.href.path() && l.fragment() == Some("md.fn.1")),
        "{links:?}"
    );
    assert!(links.iter().any(|l| l.fragment() == Some("第一节")));
    assert!(second.blocks.iter().any(|b| matches!(b, Block::Note(_))));
    assert!(second.anchors.iter().any(|a| a.fragment == "md.fn.1"));
}

#[test]
fn markdown_semantic_blocks_formatting_and_math() {
    let md = r#"# Markdown

**bold** *italic* ~~removed~~ <sup>2</sup> `<code>` $x+1$.

$5 and $10.

$$E=mc^2$$

> [!TIP]
> Read this.

- [x] done
  - [ ] next

| a | b |
|---|---|
| 1 | 2 |

```rust
# not a heading
let a = 1;
```
"#;
    let opened = open_bytes(md.as_bytes(), "notes.md").unwrap();
    assert_eq!(opened.book().sections.len(), 1);
    let s = opened.source().parse_section(0).unwrap();
    let plain = prose(&s);
    for expected in ["提示", "$5 and $10", "☑", "☐", "<code>", "# not a heading"] {
        assert!(plain.contains(expected), "{plain}");
    }
    let b = &s.blocks;
    assert!(b.iter().any(|b| matches!(b, Block::Quote(_))));
    assert!(b.iter().any(|b| matches!(b, Block::Table(_))));
    assert!(
        b.iter()
            .flat_map(Block::text_blocks)
            .any(|b| b.kind == TextBlockKind::Preformatted
                && b.style.code_role == Some(rebook_publication::CodeRole::Confirmed))
    );
    assert!(
        b.iter()
            .flat_map(Block::text_blocks)
            .any(|b| matches!(b.kind, TextBlockKind::ListItem { .. }))
    );
    assert!(inlines(&s).any(
        |i| matches!(i,Inline::Text(t) if t.style.strikethrough && t.text.contains("removed"))
    ));
    assert_eq!(
        inlines(&s).filter(|i| matches!(i, Inline::Math(_))).count(),
        2
    );
}

#[test]
fn markdown_allows_only_local_image_references() {
    let md = r#"---
cover: cover.jpg
---
![A](./fig/a%20b.png)
![B](../out.png)
![C](%2e%2e/private.jpg)
![D](https://example.com/a.jpg)
![E](file:///secret.png)
![F](/private.png)
![G](C:/secret.png)
![H](secret.txt)
![I](a%5Cb.png)

<img src="images/local.webp" onclick="alert(1)" />

`![literal](ignored.png)`
"#;
    assert_eq!(
        markdown_image_paths(md.as_bytes()).unwrap(),
        ["cover.jpg", "fig/a b.png", "images/local.webp"]
    );
    let safe = render::sanitize(
        r#"<b onclick="x">ok</b><a href="javascript:evil">x</a><iframe src="x"></iframe>"#,
        |_, _| String::new(),
    );
    assert_eq!(safe, "<b>ok</b><a>x</a>");
    let opened = open_bytes(md.as_bytes(), "sample.md").unwrap();
    assert!(prose(&opened.source().parse_section(0).unwrap()).contains("［B］"));
}

#[test]
fn markdown_zip_reads_one_document_and_streams_images() {
    let md = b"---\ncover: map.png\n---\n# Field notes\n\n![map](map.png)";
    let mut png = Vec::new();
    image::DynamicImage::new_rgb8(300, 180)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let zip = zip_entries(&[
        ("book/content.md", md),
        ("book/map.png", &png),
        ("__MACOSX/._content.md", b"metadata"),
    ]);
    let opened = open_bytes(zip, "example.zip").unwrap();
    assert_eq!(opened.format(), BookFormat::MarkdownZip);
    assert_eq!(opened.cover_bytes().unwrap(), png);
    let src = opened.source();
    let href = PublicationUrl::parse("Text/image-1.png").unwrap();
    assert_eq!(
        src.image_resource_dimensions(&href).unwrap(),
        Some([300, 180])
    );
    let s = src.parse_section(0).unwrap();
    assert!(
        s.blocks
            .iter()
            .any(|b| matches!(b, Block::Image(_) | Block::Figure(_)))
    );
    assert!(open_bytes(zip_entries(&[("a.md", md), ("b.MD", md)]), "multi.zip").is_err());
    assert!(open_bytes(zip_entries(&[("abc.txt", md)]), "plain.zip").is_err());
}

#[test]
fn markdown_data_images_and_mermaid_use_native_resources() {
    let md = "![pixel](data:image/png;base64,aGVsbG8=)\n\n```mermaid\nflowchart LR\n A --> B\n```\n\n```mermaid\ninvalid\n```";
    let opened = open_bytes(md.as_bytes(), "demo.md").unwrap();
    let src = opened.source();
    let href = PublicationUrl::parse("Text/embedded-0.png").unwrap();
    assert_eq!(&*src.resource(&href).unwrap().bytes, b"hello");
    let svg = PublicationUrl::parse("Text/embedded-1.svg").unwrap();
    assert!(src.raster_resource_dimensions(&svg).unwrap().is_some());
    assert!(src.raster_resource(&svg).unwrap().is_some());
    assert!(prose(&src.parse_section(0).unwrap()).contains("invalid"));
}

#[test]
fn markdown_without_headings_splits_only_at_block_boundaries() {
    let md = "No headings.\n\n".repeat(10000);
    let opened = open_bytes(md.as_bytes(), "Reading notes.md").unwrap();
    assert_eq!(opened.book().metadata.title, "Reading notes");
    assert!(opened.book().sections.len() > 1);
    assert!(
        opened.book().sections[1]
            .properties
            .iter()
            .any(|p| p == rebook_publication::CONTINUATION_SECTION_PROPERTY)
    );
}
