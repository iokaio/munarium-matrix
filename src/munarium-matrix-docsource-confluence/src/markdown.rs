// SPDX-License-Identifier: Apache-2.0
use std::fmt::Write;

use munarium_matrix_docsource::{DocError, Result};
use serde::Deserialize;

#[derive(Deserialize)]
struct Node {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    content: Vec<Node>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    attrs: Attributes,
}

#[derive(Default, Deserialize)]
struct Attributes {
    level: Option<usize>,
    colspan: Option<usize>,
    rowspan: Option<usize>,
    text: Option<String>,
}

pub(crate) fn render(value: &str, limit: u64) -> Result<Vec<u8>> {
    let root: Node = serde_json::from_str(value).map_err(|_| DocError::UnsupportedMedia)?;
    if root.kind != "doc" {
        return Err(DocError::UnsupportedMedia);
    }
    let mut output = String::new();
    for block in &root.content {
        render_block(block, &mut output, limit)?;
    }
    while output.ends_with('\n') {
        output.pop();
    }
    if !output.is_empty() {
        output.push('\n');
    }
    check(&output, limit)?;
    Ok(output.into_bytes())
}

fn render_block(node: &Node, output: &mut String, limit: u64) -> Result<()> {
    match node.kind.as_str() {
        "heading" => {
            let level = node
                .attrs
                .level
                .filter(|level| (1..=6).contains(level))
                .ok_or(DocError::UnsupportedMedia)?;
            output.push_str(&"#".repeat(level));
            output.push(' ');
            inline(node, output, false, limit)?;
            output.push_str("\n\n");
        }
        "paragraph" | "text" | "codeBlock" => {
            inline(node, output, false, limit)?;
            output.push_str("\n\n");
        }
        "table" => render_table(node, output, limit)?,
        "bulletList" | "orderedList" => {
            for (index, child) in node.content.iter().enumerate() {
                if node.kind == "bulletList" {
                    output.push_str("- ");
                } else {
                    write!(output, "{}. ", index + 1).map_err(|_| DocError::Invalid)?;
                }
                inline(child, output, true, limit)?;
                output.push('\n');
            }
            output.push('\n');
        }
        "rule" => output.push_str("---\n\n"),
        _ => {
            // Containers such as panels retain the paragraphs and tables they
            // contain. Opaque extensions and media have no exportable text.
            for child in &node.content {
                render_block(child, output, limit)?;
            }
        }
    }
    check(output, limit)
}

fn inline(node: &Node, output: &mut String, one_line: bool, limit: u64) -> Result<()> {
    match node.kind.as_str() {
        "text" => escaped(&node.text, output),
        "hardBreak" if one_line => output.push(' '),
        "hardBreak" => output.push_str("  \n"),
        "emoji" | "mention" | "status" => {
            if let Some(text) = &node.attrs.text {
                escaped(text, output);
            }
        }
        _ => {
            for (index, child) in node.content.iter().enumerate() {
                if one_line
                    && index > 0
                    && matches!(child.kind.as_str(), "paragraph" | "heading" | "listItem")
                {
                    output.push(' ');
                }
                inline(child, output, one_line, limit)?;
            }
        }
    }
    check(output, limit)
}

fn escaped(value: &str, output: &mut String) {
    for ch in value.chars() {
        if "\\`*_{}[]<>()#+-.!|&~".contains(ch) {
            output.push('\\');
        }
        output.push(if ch.is_whitespace() || ch.is_control() {
            ' '
        } else {
            ch
        });
    }
}

fn render_table(table: &Node, output: &mut String, limit: u64) -> Result<()> {
    const MAX_COLUMNS: usize = 256;
    let mut grid = Vec::new();
    let mut occupied_until = [0; MAX_COLUMNS];
    let mut width = 0;
    let mut text_bytes = 0_u64;
    for (row_index, row) in table.content.iter().enumerate() {
        if row.kind != "tableRow" {
            return Err(DocError::UnsupportedMedia);
        }
        let mut values = Vec::new();
        let mut column = 0;
        for cell in &row.content {
            if !matches!(cell.kind.as_str(), "tableCell" | "tableHeader") {
                return Err(DocError::UnsupportedMedia);
            }
            while column < MAX_COLUMNS && occupied_until[column] > row_index {
                values.push(String::new());
                column += 1;
            }
            let columns = cell.attrs.colspan.unwrap_or(1);
            let rows = cell.attrs.rowspan.unwrap_or(1);
            let end = column
                .checked_add(columns)
                .filter(|end| *end <= MAX_COLUMNS)
                .ok_or(DocError::TooLarge)?;
            let end_row = row_index
                .checked_add(rows)
                .filter(|end| *end <= table.content.len())
                .ok_or(DocError::UnsupportedMedia)?;
            if columns == 0
                || rows == 0
                || occupied_until[column..end]
                    .iter()
                    .any(|until| *until > row_index)
            {
                return Err(DocError::UnsupportedMedia);
            }
            occupied_until[column..end].fill(end_row);
            let mut value = String::new();
            inline(cell, &mut value, true, limit)?;
            text_bytes = text_bytes.saturating_add(value.len() as u64);
            if text_bytes > limit {
                return Err(DocError::TooLarge);
            }
            values.push(value);
            values.resize_with(end, String::new);
            column = end;
        }
        width = width.max(column);
        grid.push(values);
    }
    if width == 0 {
        return Ok(());
    }
    for (index, row) in grid.iter().enumerate() {
        output.push('|');
        for column in 0..width {
            write!(
                output,
                " {} |",
                row.get(column).map_or("", |value| value.trim())
            )
            .map_err(|_| DocError::Invalid)?;
        }
        output.push('\n');
        if index == 0 {
            output.push('|');
            for _ in 0..width {
                output.push_str(" --- |");
            }
            output.push('\n');
        }
        check(output, limit)?;
    }
    output.push('\n');
    Ok(())
}

fn check(output: &str, limit: u64) -> Result<()> {
    if output.len() as u64 > limit {
        return Err(DocError::TooLarge);
    }
    Ok(())
}
