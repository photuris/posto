//! Converts sanitised email HTML into structured, anti-spoofing CommonMark/GFM
//! Markdown for GPUI Kit's `TextView::markdown`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;

use html5ever::interface::{Attribute, ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink as _};
use html5ever::{LocalName, Namespace, ParseOpts, QualName, parse_document};
use serde::{Deserialize, Serialize};

/// Rendering mode for [`to_markdown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailRenderMode {
    /// Rich mail view with Posto surfaces (`card`, `footnote`) and custom blocks
    /// (`posto-button`, `posto-image`).
    Rich,
    /// Flat Reader Mode without Posto surfaces or custom fenced blocks.
    Reader,
}

/// JSON payload for a `posto-button` fenced code block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailButton {
    /// Visible CTA label.
    pub label: String,
    /// Allowed destination URL (`http:`, `https:`, or `mailto:`).
    pub url: String,
    /// Optional non-neutral hex background colour (`#rrggbb`).
    pub bg: Option<String>,
}

/// JSON payload for a `posto-image` fenced code block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailImage {
    /// Allowed image URL (`http:`, `https:`, or non-SVG `data:image/`).
    pub url: String,
    /// Image alt text.
    pub alt: String,
    /// Optional wrapping link URL (`http:`, `https:`, or `mailto:`).
    pub link: Option<String>,
    /// Resolved CSS/HTML width in pixels, if known.
    pub width: Option<u32>,
    /// True when the image carries a positive CSS `border-radius`.
    pub rounded: bool,
}

/// Fenced code language for rendered CTA buttons.
pub const BUTTON_LANG: &str = "posto-button";

/// Fenced code language for rendered hero/banner images.
pub const IMAGE_LANG: &str = "posto-image";

/// Block-surface name for callout cards (`> [!card]`).
pub const CARD_SURFACE: &str = "card";

/// Block-surface name for footnotes and fine print (`> [!footnote]`).
pub const FOOTNOTE_SURFACE: &str = "footnote";

/// Converts sanitised HTML into escaped CommonMark/GFM Markdown.
pub fn to_markdown(sanitised_html: &str, mode: MailRenderMode) -> String {
    if sanitised_html.trim().is_empty() {
        return String::new();
    }

    let dom = parse_dom(sanitised_html);
    let root = dom.find_body().unwrap_or(0);
    let children = dom.children(root).to_vec();

    let ctx = RenderCtx {
        dom: &dom,
        mode,
        in_data_table: false,
    };

    let mut blocks = Vec::new();
    ctx.emit_children_blocks(&children, true, &mut blocks);
    join_blocks(blocks, true)
}

// ---------------------------------------------------------------------------
// Arena DOM & html5ever TreeSink
// ---------------------------------------------------------------------------

type NodeId = usize;

struct Dom {
    nodes: Vec<DomNode>,
}

enum DomNode {
    Document {
        children: Vec<NodeId>,
    },
    Element {
        name: QualName,
        attrs: Vec<(String, String)>,
        children: Vec<NodeId>,
    },
    Text(String),
    Ignored,
}

#[derive(Debug)]
struct OwnedElemName(QualName);

impl ElemName for OwnedElemName {
    fn ns(&self) -> &Namespace {
        &self.0.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

struct ArenaState {
    nodes: Vec<DomNode>,
    parents: Vec<Option<NodeId>>,
    templates: HashMap<NodeId, NodeId>,
}

impl ArenaState {
    fn new() -> Self {
        Self {
            nodes: vec![DomNode::Document {
                children: Vec::new(),
            }],
            parents: vec![None],
            templates: HashMap::new(),
        }
    }

    fn alloc(&mut self, node: DomNode) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(node);
        self.parents.push(None);
        id
    }

    fn children_mut(&mut self, id: NodeId) -> Option<&mut Vec<NodeId>> {
        match &mut self.nodes[id] {
            DomNode::Document { children } | DomNode::Element { children, .. } => Some(children),
            DomNode::Text(_) | DomNode::Ignored => None,
        }
    }

    fn detach(&mut self, target: NodeId) {
        if let Some(parent) = self.parents[target].take()
            && let Some(children) = self.children_mut(parent)
            && let Some(pos) = children.iter().position(|&c| c == target)
        {
            children.remove(pos);
        }
    }

    fn append_to(&mut self, parent: NodeId, child: NodeOrText<NodeId>) {
        match child {
            NodeOrText::AppendText(text) => {
                let last_text = self.children_mut(parent).and_then(|c| c.last().copied());
                if let Some(last_id) = last_text
                    && let DomNode::Text(existing) = &mut self.nodes[last_id]
                {
                    existing.push_str(&text);
                    return;
                }
                let text_id = self.alloc(DomNode::Text(text.to_string()));
                self.parents[text_id] = Some(parent);
                if let Some(children) = self.children_mut(parent) {
                    children.push(text_id);
                }
            }
            NodeOrText::AppendNode(child_id) => {
                self.detach(child_id);
                self.parents[child_id] = Some(parent);
                if let Some(children) = self.children_mut(parent) {
                    children.push(child_id);
                }
            }
        }
    }

    fn append_before(&mut self, sibling: NodeId, new_node: NodeOrText<NodeId>) {
        let Some(parent) = self.parents[sibling] else {
            return;
        };
        match new_node {
            NodeOrText::AppendText(text) => {
                let prev_id = self.children_mut(parent).and_then(|children| {
                    let pos = children.iter().position(|&c| c == sibling)?;
                    (pos > 0).then(|| children[pos - 1])
                });
                if let Some(prev) = prev_id
                    && let DomNode::Text(existing) = &mut self.nodes[prev]
                {
                    existing.push_str(&text);
                    return;
                }
                let text_id = self.alloc(DomNode::Text(text.to_string()));
                self.parents[text_id] = Some(parent);
                if let Some(children) = self.children_mut(parent)
                    && let Some(pos) = children.iter().position(|&c| c == sibling)
                {
                    children.insert(pos, text_id);
                }
            }
            NodeOrText::AppendNode(child_id) => {
                self.detach(child_id);
                self.parents[child_id] = Some(parent);
                if let Some(children) = self.children_mut(parent)
                    && let Some(pos) = children.iter().position(|&c| c == sibling)
                {
                    children.insert(pos, child_id);
                }
            }
        }
    }
}

struct ArenaSink {
    state: RefCell<ArenaState>,
}

impl ArenaSink {
    fn new() -> Self {
        Self {
            state: RefCell::new(ArenaState::new()),
        }
    }
}

impl TreeSink for ArenaSink {
    type Handle = NodeId;
    type Output = Dom;
    type ElemName<'a> = OwnedElemName;

    fn finish(self) -> Dom {
        Dom {
            nodes: self.state.into_inner().nodes,
        }
    }

    fn parse_error(&self, _msg: std::borrow::Cow<'static, str>) {}

    fn get_document(&self) -> NodeId {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> OwnedElemName {
        let state = self.state.borrow();
        match &state.nodes[*target] {
            DomNode::Element { name, .. } => OwnedElemName(name.clone()),
            _ => panic!("elem_name called on non-element node"),
        }
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> NodeId {
        let mut state = self.state.borrow_mut();
        let attrs = attrs
            .into_iter()
            .map(|a| {
                (
                    a.name.local.to_string().to_ascii_lowercase(),
                    a.value.to_string(),
                )
            })
            .collect();
        let id = state.alloc(DomNode::Element {
            name,
            attrs,
            children: Vec::new(),
        });
        if flags.template {
            let frag = state.alloc(DomNode::Document {
                children: Vec::new(),
            });
            state.templates.insert(id, frag);
        }
        id
    }

    fn create_comment(&self, _text: StrTendril) -> NodeId {
        self.state.borrow_mut().alloc(DomNode::Ignored)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> NodeId {
        self.state.borrow_mut().alloc(DomNode::Ignored)
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        self.state.borrow_mut().append_to(*parent, child);
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        let has_parent = self.state.borrow().parents[*element].is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        *self
            .state
            .borrow()
            .templates
            .get(target)
            .expect("template contents missing")
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        *x == *y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        self.state.borrow_mut().append_before(*sibling, new_node);
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut state = self.state.borrow_mut();
        if let DomNode::Element {
            attrs: existing, ..
        } = &mut state.nodes[*target]
        {
            for attr in attrs {
                let key = attr.name.local.to_string().to_ascii_lowercase();
                if !existing.iter().any(|(k, _)| k == &key) {
                    existing.push((key, attr.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &NodeId) {
        self.state.borrow_mut().detach(*target);
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut state = self.state.borrow_mut();
        let moved = match state.children_mut(*node) {
            Some(c) => std::mem::take(c),
            None => return,
        };
        for child in moved {
            state.parents[child] = Some(*new_parent);
            if let Some(children) = state.children_mut(*new_parent) {
                children.push(child);
            }
        }
    }
}

fn parse_dom(html: &str) -> Dom {
    parse_document(ArenaSink::new(), ParseOpts::default()).one(html)
}

impl Dom {
    fn tag(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id] {
            DomNode::Element { name, .. } => Some(name.local.as_ref()),
            _ => None,
        }
    }

    fn attr(&self, id: NodeId, key: &str) -> Option<&str> {
        match &self.nodes[id] {
            DomNode::Element { attrs, .. } => attrs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }

    fn has_attr(&self, id: NodeId, key: &str) -> bool {
        self.attr(id, key).is_some()
    }

    fn children(&self, id: NodeId) -> &[NodeId] {
        match &self.nodes[id] {
            DomNode::Document { children } | DomNode::Element { children, .. } => children,
            DomNode::Text(_) | DomNode::Ignored => &[],
        }
    }

    fn find_body(&self) -> Option<NodeId> {
        let mut stack = vec![0usize];
        while let Some(id) = stack.pop() {
            if self.tag(id) == Some("body") {
                return Some(id);
            }
            for &child in self.children(id).iter().rev() {
                stack.push(child);
            }
        }
        None
    }

    fn style(&self, id: NodeId) -> InlineStyle {
        match self.attr(id, "style") {
            Some(s) => parse_inline_style(s),
            None => InlineStyle::default(),
        }
    }

    fn bg_color(&self, id: NodeId, style: &InlineStyle) -> Option<String> {
        if let Some(css_bg) = &style.bg_color.value {
            return css_bg.clone();
        }
        self.attr(id, "bgcolor").and_then(parse_hex_color)
    }

    fn non_neutral_bg(&self, id: NodeId, style: &InlineStyle) -> Option<String> {
        self.bg_color(id, style)
            .filter(|hex| !is_neutral_surface_color(hex))
    }

    fn resolve_image_dims(&self, id: NodeId, style: &InlineStyle) -> (Option<f32>, Option<f32>) {
        let css_w = style.width.value.flatten();
        let html_w = self.attr(id, "width").and_then(parse_px);
        let max_w = style.max_width.value.flatten();
        let w = css_w.or(html_w).or(max_w);

        let css_h = style.height.value.flatten();
        let html_h = self.attr(id, "height").and_then(parse_px);
        let h = css_h.or(html_h);

        (w, h)
    }

    fn is_surviving_image(&self, id: NodeId) -> bool {
        if self.tag(id) != Some("img") {
            return false;
        }
        let style = self.style(id);
        if self.is_hidden_direct(id, &style) {
            return false;
        }
        let Some(src) = self.attr(id, "src") else {
            return false;
        };
        if !is_allowed_image_url(src) {
            return false;
        }
        let (w, h) = self.resolve_image_dims(id, &style);
        if w == Some(0.0) || h == Some(0.0) {
            return false;
        }
        if let (Some(w), Some(h)) = (w, h)
            && w <= 3.0
            && h <= 3.0
        {
            return false;
        }
        true
    }

    fn is_hidden_direct(&self, id: NodeId, style: &InlineStyle) -> bool {
        if matches!(
            self.tag(id),
            Some("script" | "style" | "head" | "title" | "meta" | "link" | "template")
        ) {
            return true;
        }
        if self.has_attr(id, "hidden") {
            return true;
        }
        if style.display.value.as_deref() == Some("none") {
            return true;
        }
        if matches!(
            style.visibility.value.as_deref(),
            Some("hidden" | "collapse")
        ) {
            return true;
        }
        if style.mso_hide.value.as_deref() == Some("all") {
            return true;
        }
        if style.opacity.value == Some(0.0) {
            return true;
        }
        if (style.max_height.value == Some(Some(0.0)) || style.height.value == Some(Some(0.0)))
            && style.overflow_y.value.as_deref() == Some("hidden")
        {
            return true;
        }
        if (style.max_width.value == Some(Some(0.0)) || style.width.value == Some(Some(0.0)))
            && style.overflow_x.value.as_deref() == Some("hidden")
        {
            return true;
        }
        false
    }

    fn is_hidden(&self, id: NodeId) -> bool {
        let Some(_) = self.tag(id) else {
            return false;
        };
        let style = self.style(id);
        if self.is_hidden_direct(id, &style) {
            return true;
        }
        let zero_font = style.font_size.value == Some(Some(0.0))
            || (style.font_size.value.flatten().is_some_and(|fs| fs <= 1.0)
                && style
                    .line_height
                    .value
                    .flatten()
                    .is_some_and(|lh| lh <= 1.0));
        zero_font && !self.subtree_has_surviving_image(id)
    }

    fn subtree_has_surviving_image(&self, id: NodeId) -> bool {
        if self.tag(id) == Some("img") {
            return self.is_surviving_image(id);
        }
        for &child in self.children(id) {
            if self.tag(child).is_some() {
                let child_style = self.style(child);
                if self.is_hidden_direct(child, &child_style) {
                    continue;
                }
                if self.subtree_has_surviving_image(child) {
                    return true;
                }
            }
        }
        false
    }

    fn has_visible_text(&self, id: NodeId) -> bool {
        let mut stack = self.children(id).to_vec();
        while let Some(cur) = stack.pop() {
            match &self.nodes[cur] {
                DomNode::Text(t) => {
                    if !normalize_text_trimmed(t).is_empty() {
                        return true;
                    }
                }
                DomNode::Element { .. } => {
                    if self.is_hidden(cur) {
                        continue;
                    }
                    if self.tag(cur) == Some("pre") {
                        let raw = self.collect_pre_text(cur);
                        if !raw.strip_suffix('\n').unwrap_or(&raw).is_empty() {
                            return true;
                        }
                        continue;
                    }
                    if self.tag(cur) == Some("code") {
                        if !self.collect_code_text(cur).is_empty() {
                            return true;
                        }
                        continue;
                    }
                    stack.extend(self.children(cur));
                }
                DomNode::Document { children } => stack.extend(children),
                DomNode::Ignored => {}
            }
        }
        false
    }

    fn normalized_plain_text(&self, id: NodeId) -> String {
        let mut raw = String::new();
        self.collect_plain_text(id, &mut raw);
        collapse_whitespace(&raw).trim().to_string()
    }

    fn collect_plain_text(&self, id: NodeId, out: &mut String) {
        for &child in self.children(id) {
            match &self.nodes[child] {
                DomNode::Text(t) => {
                    out.push_str(&strip_filler_chars(t));
                }
                DomNode::Element { .. } => {
                    if self.is_hidden(child) {
                        continue;
                    }
                    match self.tag(child) {
                        Some("br") => out.push(' '),
                        Some(
                            "p" | "div" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                            | "blockquote" | "section" | "article" | "header" | "footer" | "main"
                            | "center" | "address",
                        ) => {
                            out.push(' ');
                            self.collect_plain_text(child, out);
                            out.push(' ');
                        }
                        _ => self.collect_plain_text(child, out),
                    }
                }
                DomNode::Document { .. } => self.collect_plain_text(child, out),
                DomNode::Ignored => {}
            }
        }
    }

    fn collect_pre_text(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.collect_pre_text_inner(id, &mut out);
        out
    }

    fn collect_pre_text_inner(&self, id: NodeId, out: &mut String) {
        for &child in self.children(id) {
            match &self.nodes[child] {
                DomNode::Text(t) => out.push_str(t),
                DomNode::Element { .. } => {
                    if self.is_hidden(child) {
                        continue;
                    }
                    if self.tag(child) == Some("br") {
                        out.push('\n');
                    } else {
                        self.collect_pre_text_inner(child, out);
                    }
                }
                DomNode::Document { .. } => self.collect_pre_text_inner(child, out),
                DomNode::Ignored => {}
            }
        }
    }

    fn collect_code_text(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.collect_code_text_inner(id, &mut out);
        out
    }

    fn collect_code_text_inner(&self, id: NodeId, out: &mut String) {
        for &child in self.children(id) {
            match &self.nodes[child] {
                DomNode::Text(t) => {
                    let mut chars = t.chars().peekable();
                    while let Some(c) = chars.next() {
                        if c == '\r' {
                            if chars.peek() == Some(&'\n') {
                                chars.next();
                            }
                            out.push(' ');
                        } else if c == '\n' {
                            out.push(' ');
                        } else {
                            out.push(c);
                        }
                    }
                }
                DomNode::Element { .. } => {
                    if self.is_hidden(child) {
                        continue;
                    }
                    if self.tag(child) == Some("br") {
                        out.push(' ');
                    } else {
                        self.collect_code_text_inner(child, out);
                    }
                }
                DomNode::Document { .. } => self.collect_code_text_inner(child, out),
                DomNode::Ignored => {}
            }
        }
    }

    fn has_surviving_hr_descendant(&self, id: NodeId) -> bool {
        for &child in self.children(id) {
            if self.tag(child).is_none() || self.is_hidden(child) {
                continue;
            }
            if self.tag(child) == Some("hr") {
                return true;
            }
            if self.has_surviving_hr_descendant(child) {
                return true;
            }
        }
        false
    }

    fn visible_table_rows(&self, table: NodeId) -> Vec<Vec<NodeId>> {
        let mut rows = Vec::new();
        self.collect_table_rows(table, &mut rows);
        rows
    }

    fn collect_table_rows(&self, parent: NodeId, rows: &mut Vec<Vec<NodeId>>) {
        for &child in self.children(parent) {
            let Some(tag) = self.tag(child) else {
                continue;
            };
            if self.is_hidden(child) {
                continue;
            }
            match tag {
                "thead" | "tbody" | "tfoot" => self.collect_table_rows(child, rows),
                "tr" => {
                    let cells: Vec<NodeId> = self
                        .children(child)
                        .iter()
                        .copied()
                        .filter(|&c| matches!(self.tag(c), Some("td" | "th")) && !self.is_hidden(c))
                        .collect();
                    if !cells.is_empty() {
                        rows.push(cells);
                    }
                }
                _ => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Inline CSS Parser & Cascade
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Cascaded<T> {
    value: Option<T>,
    important: bool,
}

impl<T> Default for Cascaded<T> {
    fn default() -> Self {
        Self {
            value: None,
            important: false,
        }
    }
}

impl<T> Cascaded<T> {
    fn set(&mut self, value: T, important: bool) {
        if self.value.is_none() || important || !self.important {
            self.value = Some(value);
            self.important = important;
        }
    }
}

#[derive(Clone, Debug, Default)]
struct BorderSide {
    width: Cascaded<f32>,
    style: Cascaded<String>,
}

impl BorderSide {
    fn is_visible(&self) -> bool {
        self.width.value.is_some_and(|w| w > 0.0)
            && self
                .style
                .value
                .as_deref()
                .is_some_and(|s| !matches!(s, "none" | "hidden"))
    }
}

#[derive(Clone, Debug, Default)]
struct InlineStyle {
    display: Cascaded<String>,
    visibility: Cascaded<String>,
    mso_hide: Cascaded<String>,
    opacity: Cascaded<f32>,
    width: Cascaded<Option<f32>>,
    height: Cascaded<Option<f32>>,
    max_width: Cascaded<Option<f32>>,
    max_height: Cascaded<Option<f32>>,
    font_size: Cascaded<Option<f32>>,
    line_height: Cascaded<Option<f32>>,
    overflow_x: Cascaded<String>,
    overflow_y: Cascaded<String>,
    bg_color: Cascaded<Option<String>>,
    padding: [Cascaded<f32>; 4], // top, right, bottom, left
    borders: [BorderSide; 4],    // top, right, bottom, left
    border_radius: Cascaded<bool>,
}

impl InlineStyle {
    fn has_card_padding(&self) -> bool {
        self.padding
            .iter()
            .all(|p| p.value.is_some_and(|v| v >= 10.0))
    }

    fn has_any_positive_padding(&self) -> bool {
        self.padding
            .iter()
            .any(|p| p.value.is_some_and(|v| v > 0.0))
    }

    fn has_visible_border(&self) -> bool {
        self.borders.iter().any(BorderSide::is_visible)
    }

    fn has_border_radius(&self) -> bool {
        self.border_radius.value == Some(true)
    }
}

fn parse_inline_style(raw: &str) -> InlineStyle {
    let mut style = InlineStyle::default();

    for decl in raw.split(';') {
        let Some((prop_raw, val_raw)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop_raw.trim().to_ascii_lowercase();
        if prop.is_empty() {
            continue;
        }
        let (val, important) = strip_important(val_raw.trim());
        if val.is_empty() {
            continue;
        }

        match prop.as_str() {
            "display" => {
                if let Some(kw) = parse_display_value(val) {
                    style.display.set(kw, important);
                }
            }
            "visibility" => {
                let kw = val.to_ascii_lowercase();
                if is_visibility_keyword(&kw) {
                    style.visibility.set(kw, important);
                }
            }
            "mso-hide" => {
                let kw = val.to_ascii_lowercase();
                if is_mso_hide_keyword(&kw) {
                    style.mso_hide.set(kw, important);
                }
            }
            "opacity" => {
                if let Some(op) = parse_opacity(val) {
                    style.opacity.set(op, important);
                }
            }
            "width" => {
                if let Some(len) = parse_css_length(val) {
                    style.width.set(len, important);
                }
            }
            "height" => {
                if let Some(len) = parse_css_length(val) {
                    style.height.set(len, important);
                }
            }
            "max-width" => {
                if let Some(len) = parse_css_length(val) {
                    style.max_width.set(len, important);
                }
            }
            "max-height" => {
                if let Some(len) = parse_css_length(val) {
                    style.max_height.set(len, important);
                }
            }
            "font-size" => {
                if let Some(len) = parse_css_length(val) {
                    style.font_size.set(len, important);
                }
            }
            "line-height" => {
                if let Some(len) = parse_css_length(val) {
                    style.line_height.set(len, important);
                }
            }
            "overflow" => {
                let toks: Vec<String> = val
                    .split_whitespace()
                    .map(str::to_ascii_lowercase)
                    .collect();
                match toks.as_slice() {
                    [only] if is_overflow_keyword(only) => {
                        style.overflow_x.set(only.clone(), important);
                        style.overflow_y.set(only.clone(), important);
                    }
                    [x, y] if is_overflow_axis_keyword(x) && is_overflow_axis_keyword(y) => {
                        style.overflow_x.set(x.clone(), important);
                        style.overflow_y.set(y.clone(), important);
                    }
                    _ => {}
                }
            }
            "overflow-x" => {
                let kw = val.to_ascii_lowercase();
                if is_overflow_keyword(&kw) {
                    style.overflow_x.set(kw, important);
                }
            }
            "overflow-y" => {
                let kw = val.to_ascii_lowercase();
                if is_overflow_keyword(&kw) {
                    style.overflow_y.set(kw, important);
                }
            }
            "background-color" => {
                if is_transparent_color(val) {
                    style.bg_color.set(None, important);
                } else if let Some(hex) = parse_hex_color(val) {
                    style.bg_color.set(Some(hex), important);
                }
            }
            "background" => {
                let lower = val.to_ascii_lowercase();
                if lower == "none" || lower == "transparent" {
                    style.bg_color.set(None, important);
                } else {
                    for tok in css_tokens(val) {
                        if let Some(hex) = parse_hex_color(tok) {
                            style.bg_color.set(Some(hex), important);
                            break;
                        }
                    }
                }
            }
            "padding" => {
                if let Some([t, r, b, l]) = parse_four_sides_px(val) {
                    style.padding[0].set(t, important);
                    style.padding[1].set(r, important);
                    style.padding[2].set(b, important);
                    style.padding[3].set(l, important);
                }
            }
            "padding-top" => {
                if let Some(px) = parse_px(val) {
                    style.padding[0].set(px, important);
                }
            }
            "padding-right" => {
                if let Some(px) = parse_px(val) {
                    style.padding[1].set(px, important);
                }
            }
            "padding-bottom" => {
                if let Some(px) = parse_px(val) {
                    style.padding[2].set(px, important);
                }
            }
            "padding-left" => {
                if let Some(px) = parse_px(val) {
                    style.padding[3].set(px, important);
                }
            }
            "border" => {
                if let Some((w, st)) = parse_border_shorthand(val) {
                    for side in &mut style.borders {
                        side.width.set(w, important);
                        side.style.set(st.clone(), important);
                    }
                }
            }
            "border-top" => apply_border_side(&mut style.borders[0], val, important),
            "border-right" => apply_border_side(&mut style.borders[1], val, important),
            "border-bottom" => apply_border_side(&mut style.borders[2], val, important),
            "border-left" => apply_border_side(&mut style.borders[3], val, important),
            "border-width" => {
                if let Some([t, r, b, l]) = parse_four_sides_border_width(val) {
                    style.borders[0].width.set(t, important);
                    style.borders[1].width.set(r, important);
                    style.borders[2].width.set(b, important);
                    style.borders[3].width.set(l, important);
                }
            }
            "border-top-width" => {
                if let Some(w) = parse_border_width(val) {
                    style.borders[0].width.set(w, important);
                }
            }
            "border-right-width" => {
                if let Some(w) = parse_border_width(val) {
                    style.borders[1].width.set(w, important);
                }
            }
            "border-bottom-width" => {
                if let Some(w) = parse_border_width(val) {
                    style.borders[2].width.set(w, important);
                }
            }
            "border-left-width" => {
                if let Some(w) = parse_border_width(val) {
                    style.borders[3].width.set(w, important);
                }
            }
            "border-style" => {
                if let Some([t, r, b, l]) = parse_four_sides_border_style(val) {
                    style.borders[0].style.set(t, important);
                    style.borders[1].style.set(r, important);
                    style.borders[2].style.set(b, important);
                    style.borders[3].style.set(l, important);
                }
            }
            "border-top-style" => {
                let st = val.to_ascii_lowercase();
                if is_border_style(&st) {
                    style.borders[0].style.set(st, important);
                }
            }
            "border-right-style" => {
                let st = val.to_ascii_lowercase();
                if is_border_style(&st) {
                    style.borders[1].style.set(st, important);
                }
            }
            "border-bottom-style" => {
                let st = val.to_ascii_lowercase();
                if is_border_style(&st) {
                    style.borders[2].style.set(st, important);
                }
            }
            "border-left-style" => {
                let st = val.to_ascii_lowercase();
                if is_border_style(&st) {
                    style.borders[3].style.set(st, important);
                }
            }
            "border-radius"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius" => {
                let head = val.split('/').next().unwrap_or(val).trim();
                let toks: Vec<&str> = head.split_whitespace().collect();
                if !toks.is_empty()
                    && toks.len() <= 4
                    && toks.iter().all(|t| is_valid_radius_tok(t))
                {
                    let positive = toks.iter().any(|t| parse_px(t).is_some_and(|px| px > 0.0));
                    if prop == "border-radius" {
                        style.border_radius.set(positive, important);
                    } else if positive {
                        style.border_radius.set(true, important);
                    }
                }
            }
            _ => {}
        }
    }

    style
}

fn strip_important(val: &str) -> (&str, bool) {
    if let Some(bang) = val.rfind('!')
        && val[bang + 1..].trim().eq_ignore_ascii_case("important")
    {
        return (val[..bang].trim(), true);
    }
    (val, false)
}

fn css_tokens(val: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = val.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut depth = 0u32;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b if b.is_ascii_whitespace() && depth == 0 => break,
                _ => {}
            }
            i += 1;
        }
        out.push(&val[start..i]);
    }
    out
}

fn is_css_global_keyword(s: &str) -> bool {
    matches!(
        s,
        "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    )
}

fn parse_display_value(raw: &str) -> Option<String> {
    let toks: Vec<String> = raw
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    match toks.as_slice() {
        [only] => {
            if is_css_global_keyword(only)
                || matches!(
                    only.as_str(),
                    "none"
                        | "contents"
                        | "block"
                        | "inline"
                        | "run-in"
                        | "flow"
                        | "flow-root"
                        | "table"
                        | "flex"
                        | "grid"
                        | "ruby"
                        | "list-item"
                        | "inline-block"
                        | "inline-table"
                        | "inline-flex"
                        | "inline-grid"
                        | "table-row-group"
                        | "table-header-group"
                        | "table-footer-group"
                        | "table-row"
                        | "table-cell"
                        | "table-column-group"
                        | "table-column"
                        | "table-caption"
                        | "ruby-base"
                        | "ruby-text"
                        | "ruby-base-container"
                        | "ruby-text-container"
                )
            {
                Some(only.clone())
            } else {
                None
            }
        }
        _ if toks.len() == 2 || toks.len() == 3 => {
            let mut outside: Option<&str> = None;
            let mut inside: Option<&str> = None;
            let mut list_item = false;
            for tok in &toks {
                match tok.as_str() {
                    "block" | "inline" | "run-in" => {
                        if outside.is_some() {
                            return None;
                        }
                        outside = Some(tok.as_str());
                    }
                    "flow" | "flow-root" | "table" | "flex" | "grid" | "ruby" => {
                        if inside.is_some() {
                            return None;
                        }
                        inside = Some(tok.as_str());
                    }
                    "list-item" => {
                        if list_item {
                            return None;
                        }
                        list_item = true;
                    }
                    _ => return None,
                }
            }
            if list_item {
                if let Some(ins) = inside
                    && !matches!(ins, "flow" | "flow-root")
                {
                    return None;
                }
                Some(toks.join(" "))
            } else if let (Some(out), Some(ins)) = (outside, inside) {
                match (out, ins) {
                    ("block", "flow") => Some("block".to_string()),
                    ("inline", "flow") => Some("inline".to_string()),
                    ("inline", "flow-root") => Some("inline-block".to_string()),
                    _ => Some(format!("{out} {ins}")),
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

fn is_visibility_keyword(s: &str) -> bool {
    matches!(s, "visible" | "hidden" | "collapse") || is_css_global_keyword(s)
}

fn is_mso_hide_keyword(s: &str) -> bool {
    matches!(s, "all" | "none")
}

fn is_overflow_axis_keyword(s: &str) -> bool {
    matches!(s, "visible" | "hidden" | "clip" | "scroll" | "auto")
}

fn is_overflow_keyword(s: &str) -> bool {
    is_overflow_axis_keyword(s) || is_css_global_keyword(s)
}

fn is_valid_radius_tok(tok: &str) -> bool {
    if parse_px(tok).is_some() {
        return true;
    }
    if let Some(num) = tok.strip_suffix('%') {
        return num.parse::<f32>().is_ok_and(|n| n.is_finite() && n >= 0.0);
    }
    false
}

fn parse_opacity(v: &str) -> Option<f32> {
    let t = v.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let n: f32 = pct.parse().ok()?;
        return (n.is_finite() && n >= 0.0).then_some(n / 100.0);
    }
    let n: f32 = t.parse().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

/// Parses a CSS length value into `Some(Some(px))` for valid px values,
/// `Some(None)` for valid non-px CSS lengths/keywords (`100%`, `auto`, `1em`),
/// or `None` for invalid values.
fn parse_css_length(v: &str) -> Option<Option<f32>> {
    if let Some(px) = parse_px(v) {
        return Some(Some(px));
    }
    let lower = v.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "auto" | "none" | "normal" | "inherit" | "initial" | "unset"
    ) {
        return Some(None);
    }
    for unit in [
        "%", "rem", "em", "pt", "vw", "vh", "ch", "ex", "cm", "mm", "in",
    ] {
        if let Some(num) = lower.strip_suffix(unit)
            && num.parse::<f32>().is_ok_and(|n| n.is_finite() && n >= 0.0)
        {
            return Some(None);
        }
    }
    None
}

fn parse_px(v: &str) -> Option<f32> {
    let t = v.trim();
    if t.is_empty() {
        return None;
    }
    let bytes = t.as_bytes();
    let num = if bytes.len() >= 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"px") {
        &t[..t.len() - 2]
    } else {
        t
    };
    if num.is_empty() || num.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let n: f32 = num.parse().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

fn parse_four_sides_px(val: &str) -> Option<[f32; 4]> {
    let toks: Vec<f32> = val
        .split_whitespace()
        .map(parse_px)
        .collect::<Option<Vec<_>>>()?;
    match toks.as_slice() {
        [a] => Some([*a, *a, *a, *a]),
        [tb, lr] => Some([*tb, *lr, *tb, *lr]),
        [t, lr, b] => Some([*t, *lr, *b, *lr]),
        [t, r, b, l] => Some([*t, *r, *b, *l]),
        _ => None,
    }
}

fn parse_border_width(v: &str) -> Option<f32> {
    if let Some(px) = parse_px(v) {
        return Some(px);
    }
    match v.trim().to_ascii_lowercase().as_str() {
        "thin" => Some(1.0),
        "medium" => Some(3.0),
        "thick" => Some(5.0),
        _ => None,
    }
}

fn parse_four_sides_border_width(val: &str) -> Option<[f32; 4]> {
    let toks: Vec<f32> = val
        .split_whitespace()
        .map(parse_border_width)
        .collect::<Option<Vec<_>>>()?;
    match toks.as_slice() {
        [a] => Some([*a, *a, *a, *a]),
        [tb, lr] => Some([*tb, *lr, *tb, *lr]),
        [t, lr, b] => Some([*t, *lr, *b, *lr]),
        [t, r, b, l] => Some([*t, *r, *b, *l]),
        _ => None,
    }
}

fn is_border_style(s: &str) -> bool {
    matches!(
        s,
        "none"
            | "hidden"
            | "dotted"
            | "dashed"
            | "solid"
            | "double"
            | "groove"
            | "ridge"
            | "inset"
            | "outset"
    )
}

fn parse_four_sides_border_style(val: &str) -> Option<[String; 4]> {
    let toks: Vec<String> = val
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    if toks.is_empty() || toks.len() > 4 || !toks.iter().all(|t| is_border_style(t)) {
        return None;
    }
    match toks.as_slice() {
        [a] => Some([a.clone(), a.clone(), a.clone(), a.clone()]),
        [tb, lr] => Some([tb.clone(), lr.clone(), tb.clone(), lr.clone()]),
        [t, lr, b] => Some([t.clone(), lr.clone(), b.clone(), lr.clone()]),
        [t, r, b, l] => Some([t.clone(), r.clone(), b.clone(), l.clone()]),
        _ => None,
    }
}

fn parse_border_shorthand(val: &str) -> Option<(f32, String)> {
    let lower = val.trim().to_ascii_lowercase();
    if lower == "0" || lower == "none" {
        return Some((0.0, "none".to_string()));
    }
    if lower == "hidden" {
        return Some((0.0, "hidden".to_string()));
    }
    let toks = css_tokens(val);
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    let mut width: Option<f32> = None;
    let mut style: Option<String> = None;
    let mut color_seen = false;
    for tok in toks {
        let low = tok.to_ascii_lowercase();
        if width.is_none()
            && let Some(w) = parse_border_width(tok)
        {
            width = Some(w);
        } else if style.is_none() && is_border_style(&low) {
            style = Some(low);
        } else if !color_seen
            && (parse_hex_color(tok).is_some()
                || is_transparent_color(tok)
                || low == "currentcolor"
                || low.bytes().all(|b| b.is_ascii_alphabetic()))
        {
            color_seen = true;
        } else {
            return None;
        }
    }
    if width.is_none() && style.is_none() {
        return None;
    }
    let resolved_style = style.unwrap_or_else(|| "none".to_string());
    let resolved_width = match width {
        Some(w) => w,
        None => {
            if matches!(resolved_style.as_str(), "none" | "hidden") {
                0.0
            } else {
                3.0
            }
        }
    };
    Some((resolved_width, resolved_style))
}

fn apply_border_side(side: &mut BorderSide, val: &str, important: bool) {
    if let Some((w, st)) = parse_border_shorthand(val) {
        side.width.set(w, important);
        side.style.set(st, important);
    }
}

fn is_transparent_color(v: &str) -> bool {
    let lower = v.trim().to_ascii_lowercase();
    if lower == "transparent" {
        return true;
    }
    if let Some(hex) = lower.strip_prefix('#')
        && hex.len() == 8
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
        && &hex[6..8] == "00"
    {
        return true;
    }
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() == 4
            && parts[..3].iter().all(|p| p.parse::<u8>().is_ok())
            && parse_opacity(parts[3]) == Some(0.0)
        {
            return true;
        }
    }
    false
}

fn parse_hex_color(v: &str) -> Option<String> {
    let lower = v.trim().to_ascii_lowercase();
    match lower.as_str() {
        "white" => return Some("#ffffff".to_string()),
        "black" => return Some("#000000".to_string()),
        "transparent" => return None,
        _ => {}
    }

    if let Some(hex) = lower.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return match hex.len() {
            3 => {
                let b = hex.as_bytes();
                let mut out = String::with_capacity(7);
                out.push('#');
                for &ch in b {
                    out.push(ch as char);
                    out.push(ch as char);
                }
                Some(out)
            }
            6 => Some(format!("#{hex}")),
            8 => {
                if &hex[6..8] == "00" {
                    None
                } else {
                    Some(format!("#{}", &hex[..6]))
                }
            }
            _ => None,
        };
    }

    if let Some(inner) = lower.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() != 3 {
            return None;
        }
        let r: u8 = parts[0].parse().ok()?;
        let g: u8 = parts[1].parse().ok()?;
        let b: u8 = parts[2].parse().ok()?;
        return Some(format!("#{r:02x}{g:02x}{b:02x}"));
    }

    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() != 4 {
            return None;
        }
        let r: u8 = parts[0].parse().ok()?;
        let g: u8 = parts[1].parse().ok()?;
        let b: u8 = parts[2].parse().ok()?;
        let a = parse_opacity(parts[3])?;
        if a == 0.0 {
            return None;
        }
        return Some(format!("#{r:02x}{g:02x}{b:02x}"));
    }

    None
}

fn is_neutral_surface_color(hex: &str) -> bool {
    matches!(hex, "#ffffff" | "#fefefe" | "#fdfdfd")
}

// ---------------------------------------------------------------------------
// URL & Text Helpers
// ---------------------------------------------------------------------------

fn is_allowed_image_url(url: &str) -> bool {
    let t = url.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("http:") || lower.starts_with("https:") {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("data:image/") {
        return !rest.starts_with("svg+xml")
            && !rest.starts_with("svg;")
            && !rest.starts_with("svg,");
    }
    false
}

fn is_allowed_link_url(url: &str) -> bool {
    let t = url.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    lower.starts_with("http:") || lower.starts_with("https:") || lower.starts_with("mailto:")
}

fn is_invisible_filler(ch: char) -> bool {
    matches!(
        ch,
        '\u{034F}'
            | '\u{00AD}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{206A}'..='\u{206F}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{FEFF}'
    )
}

fn strip_filler_chars(s: &str) -> String {
    s.chars().filter(|&c| !is_invisible_filler(c)).collect()
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if is_invisible_filler(ch) {
            continue;
        }
        if ch.is_ascii_whitespace() || ch == '\u{00A0}' || ch == '\u{2007}' {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out
}

fn normalize_text_trimmed(s: &str) -> String {
    collapse_whitespace(s).trim().to_string()
}

fn longest_backtick_run(s: &str) -> usize {
    let mut max_run = 0usize;
    let mut cur = 0usize;
    for b in s.bytes() {
        if b == b'`' {
            cur += 1;
            max_run = max_run.max(cur);
        } else {
            cur = 0;
        }
    }
    max_run
}

fn fence_for_body(body: &str) -> String {
    let ticks = (longest_backtick_run(body) + 1).max(3);
    "`".repeat(ticks)
}

fn escape_md_text(s: &str, at_line_start: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut line_start = at_line_start;
    for ch in s.chars() {
        let escape_always = matches!(
            ch,
            '\\' | '`'
                | '*'
                | '_'
                | '['
                | ']'
                | '('
                | ')'
                | '<'
                | '>'
                | '~'
                | '#'
                | '!'
                | '|'
                | '$'
                | '&'
                | '@'
                | ':'
                | '.'
        );
        let escape_start = line_start && matches!(ch, '-' | '+' | '=');
        if escape_always || escape_start {
            out.push('\\');
        }
        out.push(ch);
        line_start = ch == '\n';
    }
    out
}

fn encode_md_destination(url: &str, in_table_cell: bool) -> String {
    let trimmed = url.trim();
    let mut out = String::with_capacity(trimmed.len() + 2);
    out.push('<');
    for ch in trimmed.chars() {
        match ch {
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            ' ' => out.push_str("%20"),
            '|' if in_table_cell => out.push_str("%7C"),
            '\\' => out.push_str("\\\\"),
            '&' => out.push_str("&amp;"),
            c if (c as u32) <= 0x1F || (c as u32) == 0x7F => {
                let _ = write!(out, "%{:02X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('>');
    out
}

fn prefix_blockquote(body: &str) -> String {
    body.lines()
        .map(|line| {
            if line.is_empty() {
                ">".to_string()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_surface(surface_name: &str, inner: &str) -> String {
    format!("> [!{surface_name}]\n>\n{}", prefix_blockquote(inner))
}

// ---------------------------------------------------------------------------
// Block & Table Classification and Rendering
// ---------------------------------------------------------------------------

enum Block {
    Hr,
    Rendered(String),
}

fn join_blocks(blocks: Vec<Block>, trim_edges: bool) -> String {
    let mut collapsed: Vec<Block> = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            Block::Hr => {
                if !matches!(collapsed.last(), Some(Block::Hr)) {
                    collapsed.push(Block::Hr);
                }
            }
            Block::Rendered(s) if !s.is_empty() => collapsed.push(Block::Rendered(s)),
            Block::Rendered(_) => {}
        }
    }

    if trim_edges {
        while matches!(collapsed.first(), Some(Block::Hr)) {
            collapsed.remove(0);
        }
        while matches!(collapsed.last(), Some(Block::Hr)) {
            collapsed.pop();
        }
    }

    collapsed
        .into_iter()
        .map(|b| match b {
            Block::Hr => "---".to_string(),
            Block::Rendered(s) => s,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

struct RenderCtx<'a> {
    dom: &'a Dom,
    mode: MailRenderMode,
    in_data_table: bool,
}

impl<'a> RenderCtx<'a> {
    fn is_block_tag(tag: &str) -> bool {
        matches!(
            tag,
            "p" | "div"
                | "section"
                | "article"
                | "header"
                | "footer"
                | "main"
                | "center"
                | "address"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "ul"
                | "ol"
                | "blockquote"
                | "pre"
                | "hr"
                | "table"
        )
    }

    fn emit_children_blocks(&self, children: &[NodeId], at_top_level: bool, out: &mut Vec<Block>) {
        let mut inline_run: Vec<NodeId> = Vec::new();

        for &child in children {
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(_) => inline_run.push(child),
                DomNode::Document { children: sub } => {
                    self.flush_inline_run(&mut inline_run, at_top_level, out);
                    self.emit_children_blocks(sub, at_top_level, out);
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden(child) {
                        continue;
                    }
                    let tag = self.dom.tag(child).unwrap_or("");
                    if Self::is_block_tag(tag) {
                        self.flush_inline_run(&mut inline_run, at_top_level, out);
                        self.emit_block_element(child, at_top_level, out);
                    } else {
                        inline_run.push(child);
                    }
                }
            }
        }

        self.flush_inline_run(&mut inline_run, at_top_level, out);
    }

    fn flush_inline_run(&self, run: &mut Vec<NodeId>, at_top_level: bool, out: &mut Vec<Block>) {
        if run.is_empty() {
            return;
        }
        let nodes = std::mem::take(run);

        if self.mode == MailRenderMode::Rich && !self.in_data_table {
            if let Some(a_id) = self.extract_sole_cta_link_from_slice(&nodes)
                && self.is_standalone_styled_cta_link(a_id)
            {
                if let Some(rendered) = self.render_button_from_link(a_id, None, None) {
                    out.push(Block::Rendered(rendered));
                }
                return;
            }
            if let Some(hero) = self.extract_sole_hero_image_from_slice(&nodes) {
                out.push(Block::Rendered(self.render_hero_image(&hero)));
                return;
            }
            if at_top_level
                && let Some(small_id) = self.extract_sole_small_from_slice(&nodes)
                && self.is_footnote_eligible_subtree(small_id)
            {
                let mut inner_blocks = Vec::new();
                self.emit_children_blocks(self.dom.children(small_id), false, &mut inner_blocks);
                let inner = join_blocks(inner_blocks, true);
                if !inner.is_empty() {
                    out.push(Block::Rendered(render_surface(FOOTNOTE_SURFACE, &inner)));
                }
                return;
            }
        }

        let mut items = Vec::new();
        for node in nodes {
            self.collect_inline_node(node, Marks::default(), false, &mut items);
        }
        let rendered = emit_inline_items(items, false);
        if !rendered.is_empty() {
            out.push(Block::Rendered(rendered));
        }
    }

    fn emit_block_element(&self, id: NodeId, at_top_level: bool, out: &mut Vec<Block>) {
        let Some(tag) = self.dom.tag(id) else {
            return;
        };
        if self.dom.is_hidden(id) {
            return;
        }

        match tag {
            "hr" => out.push(Block::Hr),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = tag.as_bytes()[1].saturating_sub(b'0') as usize;
                let mut items = Vec::new();
                for &child in self.dom.children(id) {
                    self.collect_inline_node(child, Marks::default(), false, &mut items);
                }
                // Flatten line breaks inside headings to spaces.
                flatten_line_breaks(&mut items);
                let text = emit_inline_items(items, false);
                if !text.is_empty() {
                    out.push(Block::Rendered(format!("{} {text}", "#".repeat(level))));
                }
            }
            "ul" => {
                if let Some(rendered) = self.render_list(id, false) {
                    out.push(Block::Rendered(rendered));
                }
            }
            "ol" => {
                if let Some(rendered) = self.render_list(id, true) {
                    out.push(Block::Rendered(rendered));
                }
            }
            "blockquote" => {
                let mut inner_blocks = Vec::new();
                self.emit_children_blocks(self.dom.children(id), false, &mut inner_blocks);
                let mut inner = join_blocks(inner_blocks, false);
                if !inner.is_empty() {
                    if inner.starts_with("[!") {
                        inner.insert(0, '\\');
                    }
                    out.push(Block::Rendered(prefix_blockquote(&inner)));
                }
            }
            "pre" => {
                if let Some(rendered) = self.render_pre(id) {
                    out.push(Block::Rendered(rendered));
                }
            }
            "table" => self.emit_table(id, at_top_level, out),
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "center"
            | "address" | "small" | "td" | "th" => {
                self.emit_non_table_block(id, tag, at_top_level, out);
            }
            _ => {
                self.emit_children_blocks(self.dom.children(id), at_top_level, out);
            }
        }
    }

    fn emit_non_table_block(
        &self,
        id: NodeId,
        tag: &str,
        at_top_level: bool,
        out: &mut Vec<Block>,
    ) {
        let style = self.dom.style(id);

        // Priority 1: Standalone CTA button (Rich mode only).
        if self.mode == MailRenderMode::Rich
            && !self.in_data_table
            && let Some(a_id) = self.extract_sole_cta_link(id)
            && self.is_standalone_styled_cta_link(a_id)
        {
            if let Some(rendered) = self.render_button_from_link(a_id, None, None) {
                out.push(Block::Rendered(rendered));
            }
            return;
        }

        // Priority 2: Standalone Hero/Banner image (Rich mode only).
        if self.mode == MailRenderMode::Rich
            && !self.in_data_table
            && let Some(hero) = self.extract_sole_hero_image(id)
        {
            out.push(Block::Rendered(self.render_hero_image(&hero)));
            return;
        }

        // Priority 3: Card div/section/article (Rich mode only, at_top_level).
        if self.mode == MailRenderMode::Rich
            && at_top_level
            && matches!(tag, "div" | "section" | "article")
            && self.has_card_visual_cue(id, &style)
            && self.dom.has_visible_text(id)
            && !self.dom.has_surviving_hr_descendant(id)
            && !self.has_disqualifying_nested_table(id)
        {
            let mut inner_blocks = Vec::new();
            self.emit_children_blocks(self.dom.children(id), false, &mut inner_blocks);
            let inner = join_blocks(inner_blocks, true);
            if !inner.is_empty() {
                out.push(Block::Rendered(render_surface(CARD_SURFACE, &inner)));
            }
            return;
        }

        // Priority 4: Footnote / fine print (Rich mode only, at_top_level).
        if self.mode == MailRenderMode::Rich
            && at_top_level
            && self.is_footnote_trigger(tag, &style)
            && self.is_footnote_eligible_subtree(id)
        {
            let mut inner_blocks = Vec::new();
            self.emit_children_blocks(self.dom.children(id), false, &mut inner_blocks);
            let inner = join_blocks(inner_blocks, true);
            if !inner.is_empty() {
                out.push(Block::Rendered(render_surface(FOOTNOTE_SURFACE, &inner)));
            }
            return;
        }

        // Priority 5: Ordinary block container preserving at_top_level.
        self.emit_children_blocks(self.dom.children(id), at_top_level, out);
    }

    fn emit_table(&self, table: NodeId, at_top_level: bool, out: &mut Vec<Block>) {
        let rows = self.dom.visible_table_rows(table);

        // Priority 1: Empty.
        if rows.is_empty() {
            return;
        }

        // Priority 2: Bulletproof CTA button (Rich mode only, not inside data table).
        if self.mode == MailRenderMode::Rich
            && !self.in_data_table
            && let Some(rendered) = self.try_bulletproof_cta_table(table, &rows)
        {
            out.push(Block::Rendered(rendered));
            return;
        }

        // Priority 3: Callout card (Rich mode only, at_top_level).
        if self.mode == MailRenderMode::Rich
            && at_top_level
            && rows.len() == 1
            && rows[0].len() == 1
        {
            let td = rows[0][0];
            if self.table_cell_has_card_cue(table, td)
                && self.dom.has_visible_text(td)
                && !self.dom.has_surviving_hr_descendant(td)
                && !self.has_disqualifying_nested_table(td)
            {
                let mut inner_blocks = Vec::new();
                self.emit_children_blocks(self.dom.children(td), false, &mut inner_blocks);
                let inner = join_blocks(inner_blocks, true);
                if !inner.is_empty() {
                    out.push(Block::Rendered(render_surface(CARD_SURFACE, &inner)));
                }
                return;
            }
        }

        // Priority 4: Real data table (both modes, not nested in another data table).
        if !self.in_data_table && self.is_real_data_table(table, &rows) {
            if let Some(rendered) = self.render_data_table(&rows) {
                out.push(Block::Rendered(rendered));
            }
            return;
        }

        // Priority 5: Layout table — unwrap cells preserving at_top_level.
        for row in rows {
            for cell in row {
                let cell_tag = self.dom.tag(cell).unwrap_or("td");
                self.emit_non_table_block(cell, cell_tag, at_top_level, out);
            }
        }
    }

    fn try_bulletproof_cta_table(&self, table: NodeId, rows: &[Vec<NodeId>]) -> Option<String> {
        if rows.len() != 1 || rows[0].len() != 1 {
            return None;
        }
        let td = rows[0][0];
        let a_id = self.extract_sole_cta_link(td)?;

        let table_style = self.dom.style(table);
        let td_style = self.dom.style(td);
        let a_style = self.dom.style(a_id);

        let a_bg = self.dom.non_neutral_bg(a_id, &a_style);
        let td_bg = self.dom.non_neutral_bg(td, &td_style);
        let table_bg = self.dom.non_neutral_bg(table, &table_style);

        let has_cue = a_bg.is_some()
            || td_bg.is_some()
            || table_bg.is_some()
            || (table_style.has_visible_border() && table_style.has_border_radius())
            || (td_style.has_visible_border() && td_style.has_border_radius())
            || (a_style.has_visible_border() && a_style.has_border_radius());

        if !has_cue {
            return None;
        }

        self.render_button_from_link(a_id, Some(td), Some(table))
    }

    fn has_card_visual_cue(&self, id: NodeId, style: &InlineStyle) -> bool {
        self.dom.non_neutral_bg(id, style).is_some()
            || (style.has_visible_border()
                && (style.has_border_radius() || style.has_card_padding()))
    }

    fn table_cell_has_card_cue(&self, table: NodeId, td: NodeId) -> bool {
        let table_style = self.dom.style(table);
        let td_style = self.dom.style(td);
        if self.has_card_visual_cue(table, &table_style) || self.has_card_visual_cue(td, &td_style)
        {
            return true;
        }
        // Also allow border on <table> combined with padding/radius on <td> (or vice versa).
        (table_style.has_visible_border() || td_style.has_visible_border())
            && (table_style.has_border_radius()
                || td_style.has_border_radius()
                || table_style.has_card_padding()
                || td_style.has_card_padding())
    }

    fn has_disqualifying_nested_table(&self, container: NodeId) -> bool {
        for &child in self.dom.children(container) {
            if self.dom.tag(child).is_none() || self.dom.is_hidden(child) {
                continue;
            }
            if self.dom.tag(child) == Some("table") {
                let rows = self.dom.visible_table_rows(child);
                if rows.is_empty() || self.try_bulletproof_cta_table(child, &rows).is_some() {
                    continue;
                }
                return true;
            }
            if self.has_disqualifying_nested_table(child) {
                return true;
            }
        }
        false
    }

    fn is_footnote_trigger(&self, tag: &str, style: &InlineStyle) -> bool {
        if matches!(tag, "small" | "footer") {
            return true;
        }
        if matches!(tag, "p" | "div" | "td" | "th")
            && let Some(fs) = style.font_size.value.flatten()
            && fs > 1.0
            && fs <= 13.0
        {
            return true;
        }
        false
    }

    fn is_footnote_eligible_subtree(&self, root: NodeId) -> bool {
        let mut stack = self.dom.children(root).to_vec();
        while let Some(cur) = stack.pop() {
            let Some(tag) = self.dom.tag(cur) else {
                continue;
            };
            if self.dom.is_hidden(cur) {
                continue;
            }
            match tag {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "li" | "blockquote"
                | "pre" | "hr" => return false,
                "table" => {
                    if !self.dom.visible_table_rows(cur).is_empty() {
                        return false;
                    }
                    continue;
                }
                "img" => {
                    if self.dom.is_surviving_image(cur) {
                        return false;
                    }
                    continue;
                }
                "a" => {
                    if self.is_standalone_styled_cta_link(cur) {
                        return false;
                    }
                }
                "div" | "section" | "article" => {
                    let st = self.dom.style(cur);
                    if self.has_card_visual_cue(cur, &st) {
                        return false;
                    }
                }
                _ => {}
            }
            stack.extend(self.dom.children(cur));
        }
        true
    }

    fn is_real_data_table(&self, table: NodeId, rows: &[Vec<NodeId>]) -> bool {
        if let Some(role) = self.dom.attr(table, "role") {
            let lower = role.trim().to_ascii_lowercase();
            if lower == "presentation" || lower == "none" {
                return false;
            }
        }

        let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if max_cols < 2 {
            return false;
        }

        let any_th = rows
            .iter()
            .flatten()
            .any(|&cell| self.dom.tag(cell) == Some("th"));
        if rows.len() < 2 && !any_th {
            return false;
        }

        for row in rows {
            for &cell in row {
                if !self.is_data_table_cell_valid(cell) {
                    return false;
                }
            }
        }
        true
    }

    fn is_data_table_cell_valid(&self, cell: NodeId) -> bool {
        if self.dom.normalized_plain_text(cell).chars().count() > 240 {
            return false;
        }
        let mut block_p_div_count = 0usize;
        let mut stack = self.dom.children(cell).to_vec();
        while let Some(cur) = stack.pop() {
            let Some(tag) = self.dom.tag(cur) else {
                continue;
            };
            if self.dom.is_hidden(cur) {
                continue;
            }
            match tag {
                "table" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "blockquote"
                | "pre" | "hr" => return false,
                "p" | "div" => {
                    block_p_div_count += 1;
                    if block_p_div_count >= 2 {
                        return false;
                    }
                }
                "img" => {
                    if self.dom.is_surviving_image(cur) {
                        let st = self.dom.style(cur);
                        let (w, _) = self.dom.resolve_image_dims(cur, &st);
                        if w.is_some_and(|w| w >= 100.0) {
                            return false;
                        }
                    }
                    continue;
                }
                _ => {}
            }
            stack.extend(self.dom.children(cur));
        }
        true
    }

    fn render_data_table(&self, rows: &[Vec<NodeId>]) -> Option<String> {
        let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if max_cols < 2 {
            return None;
        }

        let table_ctx = RenderCtx {
            dom: self.dom,
            mode: self.mode,
            in_data_table: true,
        };

        let mut rendered_rows: Vec<Vec<String>> = Vec::with_capacity(rows.len());
        for row in rows {
            let mut cells = Vec::with_capacity(max_cols);
            for &cell in row {
                let mut items = Vec::new();
                for &child in self.dom.children(cell) {
                    table_ctx.collect_inline_node(child, Marks::default(), false, &mut items);
                }
                flatten_line_breaks(&mut items);
                let text = emit_inline_items(items, true);
                cells.push(text.replace('\n', " "));
            }
            while cells.len() < max_cols {
                cells.push(String::new());
            }
            rendered_rows.push(cells);
        }

        let mut lines = Vec::with_capacity(rendered_rows.len() + 1);
        lines.push(format!("| {} |", rendered_rows[0].join(" | ")));
        let sep = vec!["---"; max_cols].join(" | ");
        lines.push(format!("| {sep} |"));
        for row in &rendered_rows[1..] {
            lines.push(format!("| {} |", row.join(" | ")));
        }
        Some(lines.join("\n"))
    }

    fn extract_sole_cta_link(&self, container: NodeId) -> Option<NodeId> {
        self.extract_sole_cta_link_from_slice(self.dom.children(container))
    }

    fn extract_sole_cta_link_from_slice(&self, children: &[NodeId]) -> Option<NodeId> {
        let mut found: Option<NodeId> = None;

        for &child in children {
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(t) => {
                    if !normalize_text_trimmed(t).is_empty() {
                        return None;
                    }
                }
                DomNode::Document { children: sub } => {
                    if let Some(a) = self.extract_sole_cta_link_from_slice(sub) {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(a);
                    } else if self.slice_has_meaningful_content(sub) {
                        return None;
                    }
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden(child) {
                        continue;
                    }
                    match self.dom.tag(child) {
                        Some("a") => {
                            let href = self.dom.attr(child, "href")?;
                            if !is_allowed_link_url(href) {
                                return None;
                            }
                            if self.dom.subtree_has_surviving_image(child) {
                                return None;
                            }
                            let label = self.dom.normalized_plain_text(child);
                            let len = label.chars().count();
                            if !(1..=80).contains(&len) {
                                return None;
                            }
                            if found.is_some() {
                                return None;
                            }
                            found = Some(child);
                        }
                        Some(
                            "p" | "div" | "span" | "center" | "font" | "strong" | "b" | "em" | "i"
                            | "u",
                        ) => {
                            if let Some(a) = self.extract_sole_cta_link(child) {
                                if found.is_some() {
                                    return None;
                                }
                                found = Some(a);
                            } else if self.slice_has_meaningful_content(self.dom.children(child)) {
                                return None;
                            }
                        }
                        Some("img") => {
                            if self.dom.is_surviving_image(child) {
                                return None;
                            }
                        }
                        Some("br") => {}
                        _ => return None,
                    }
                }
            }
        }

        found
    }

    fn is_standalone_styled_cta_link(&self, a_id: NodeId) -> bool {
        let style = self.dom.style(a_id);
        if self.dom.non_neutral_bg(a_id, &style).is_some() {
            return true;
        }
        matches!(
            style.display.value.as_deref(),
            Some("inline-block" | "block")
        ) && style.has_visible_border()
            && style.has_border_radius()
            && style.has_any_positive_padding()
    }

    fn render_button_from_link(
        &self,
        a_id: NodeId,
        td: Option<NodeId>,
        table: Option<NodeId>,
    ) -> Option<String> {
        let href = self.dom.attr(a_id, "href")?.trim().to_string();
        if !is_allowed_link_url(&href) {
            return None;
        }
        let label = self.dom.normalized_plain_text(a_id);
        let len = label.chars().count();
        if !(1..=80).contains(&len) {
            return None;
        }
        let a_style = self.dom.style(a_id);
        let bg = self
            .dom
            .non_neutral_bg(a_id, &a_style)
            .or_else(|| td.and_then(|id| self.dom.non_neutral_bg(id, &self.dom.style(id))))
            .or_else(|| table.and_then(|id| self.dom.non_neutral_bg(id, &self.dom.style(id))));

        let button = MailButton {
            label,
            url: href,
            bg,
        };
        let json = serde_json::to_string(&button).ok()?;
        let fence = fence_for_body(&json);
        Some(format!("{fence}{BUTTON_LANG}\n{json}\n{fence}"))
    }

    fn extract_sole_hero_image(&self, container: NodeId) -> Option<MailImage> {
        self.extract_sole_hero_image_from_slice(self.dom.children(container))
    }

    fn extract_sole_hero_image_from_slice(&self, children: &[NodeId]) -> Option<MailImage> {
        let (img_id, link) = self.find_sole_image_in_slice(children, None)?;
        let style = self.dom.style(img_id);
        let (width, _) = self.dom.resolve_image_dims(img_id, &style);
        let rounded = style.has_border_radius();
        if !rounded && !width.is_some_and(|w| w >= 300.0) {
            return None;
        }
        let url = self.dom.attr(img_id, "src")?.trim().to_string();
        let alt = self
            .dom
            .attr(img_id, "alt")
            .map(normalize_text_trimmed)
            .unwrap_or_default();
        Some(MailImage {
            url,
            alt,
            link,
            width: width.map(|w| w.round() as u32),
            rounded,
        })
    }

    fn find_sole_image_in_slice(
        &self,
        children: &[NodeId],
        inherited_link: Option<String>,
    ) -> Option<(NodeId, Option<String>)> {
        let mut found: Option<(NodeId, Option<String>)> = None;

        for &child in children {
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(t) => {
                    if !normalize_text_trimmed(t).is_empty() {
                        return None;
                    }
                }
                DomNode::Document { children: sub } => {
                    if let Some(hit) = self.find_sole_image_in_slice(sub, inherited_link.clone()) {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(hit);
                    } else if self.slice_has_meaningful_content(sub) {
                        return None;
                    }
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden(child) {
                        continue;
                    }
                    match self.dom.tag(child) {
                        Some("img") => {
                            if !self.dom.is_surviving_image(child) {
                                continue;
                            }
                            if found.is_some() {
                                return None;
                            }
                            found = Some((child, inherited_link.clone()));
                        }
                        Some("a") => {
                            if inherited_link.is_some() {
                                return None;
                            }
                            let href = self
                                .dom
                                .attr(child, "href")
                                .map(str::trim)
                                .filter(|u| is_allowed_link_url(u))
                                .map(str::to_string);
                            if let Some(hit) =
                                self.find_sole_image_in_slice(self.dom.children(child), href)
                            {
                                if found.is_some() {
                                    return None;
                                }
                                found = Some(hit);
                            } else if self.slice_has_meaningful_content(self.dom.children(child)) {
                                return None;
                            }
                        }
                        Some("p" | "div" | "span" | "center" | "font") => {
                            if let Some(hit) = self.find_sole_image_in_slice(
                                self.dom.children(child),
                                inherited_link.clone(),
                            ) {
                                if found.is_some() {
                                    return None;
                                }
                                found = Some(hit);
                            } else if self.slice_has_meaningful_content(self.dom.children(child)) {
                                return None;
                            }
                        }
                        Some("br") => {}
                        _ => return None,
                    }
                }
            }
        }

        found
    }

    fn extract_sole_small_from_slice(&self, children: &[NodeId]) -> Option<NodeId> {
        let mut found: Option<NodeId> = None;
        for &child in children {
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(t) => {
                    if !normalize_text_trimmed(t).is_empty() {
                        return None;
                    }
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden(child) {
                        continue;
                    }
                    if self.dom.tag(child) == Some("small") {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(child);
                    } else if self.dom.tag(child) == Some("img")
                        && !self.dom.is_surviving_image(child)
                    {
                        continue;
                    } else {
                        return None;
                    }
                }
                DomNode::Document { .. } => return None,
            }
        }
        found
    }

    fn slice_has_meaningful_content(&self, children: &[NodeId]) -> bool {
        for &child in children {
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(t) => {
                    if !normalize_text_trimmed(t).is_empty() {
                        return true;
                    }
                }
                DomNode::Document { children: sub } => {
                    if self.slice_has_meaningful_content(sub) {
                        return true;
                    }
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden(child) {
                        continue;
                    }
                    match self.dom.tag(child) {
                        Some("img") => {
                            if self.dom.is_surviving_image(child) {
                                return true;
                            }
                        }
                        Some("hr") => return true,
                        Some("br") => {}
                        _ => {
                            if self.slice_has_meaningful_content(self.dom.children(child)) {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        false
    }

    fn render_hero_image(&self, hero: &MailImage) -> String {
        let json = serde_json::to_string(hero).unwrap_or_default();
        let fence = fence_for_body(&json);
        format!("{fence}{IMAGE_LANG}\n{json}\n{fence}")
    }

    fn render_list(&self, list_id: NodeId, ordered: bool) -> Option<String> {
        let mut rendered_items = Vec::new();
        let mut index = 1usize;

        for &child in self.dom.children(list_id) {
            if self.dom.tag(child) != Some("li") || self.dom.is_hidden(child) {
                continue;
            }
            let (checkbox, skip_input) = self.detect_list_checkbox(child);
            let mut item_blocks = Vec::new();
            self.emit_list_item_children(child, skip_input, &mut item_blocks);
            let item_blocks = normalize_list_item_blocks(item_blocks);

            if item_blocks.is_empty() && checkbox.is_none() {
                continue;
            }

            let (marker, indent) = if ordered {
                let prefix = format!("{index}. ");
                let indent = " ".repeat(index.to_string().len() + 2);
                let marker = match checkbox {
                    Some(true) => format!("{prefix}[x] "),
                    Some(false) => format!("{prefix}[ ] "),
                    None => prefix,
                };
                index += 1;
                (marker, indent)
            } else {
                let marker = match checkbox {
                    Some(true) => "- [x] ".to_string(),
                    Some(false) => "- [ ] ".to_string(),
                    None => "- ".to_string(),
                };
                (marker, "  ".to_string())
            };

            let formatted = format_list_item(&marker, &indent, &item_blocks);
            rendered_items.push(formatted);
        }

        if rendered_items.is_empty() {
            None
        } else {
            Some(rendered_items.join("\n"))
        }
    }

    fn detect_list_checkbox(&self, li: NodeId) -> (Option<bool>, Option<NodeId>) {
        for &child in self.dom.children(li) {
            match &self.dom.nodes[child] {
                DomNode::Text(t) if normalize_text_trimmed(t).is_empty() => continue,
                DomNode::Element { .. } if self.dom.is_hidden(child) => continue,
                DomNode::Element { .. } => {
                    if self.is_checkbox_input(child) {
                        return (Some(self.dom.has_attr(child, "checked")), Some(child));
                    }
                    if self.dom.tag(child) == Some("p") {
                        for &sub in self.dom.children(child) {
                            match &self.dom.nodes[sub] {
                                DomNode::Text(t) if normalize_text_trimmed(t).is_empty() => {
                                    continue;
                                }
                                DomNode::Element { .. } if self.dom.is_hidden(sub) => continue,
                                DomNode::Element { .. } if self.is_checkbox_input(sub) => {
                                    return (Some(self.dom.has_attr(sub, "checked")), Some(sub));
                                }
                                _ => return (None, None),
                            }
                        }
                    }
                    return (None, None);
                }
                _ => return (None, None),
            }
        }
        (None, None)
    }

    fn is_checkbox_input(&self, id: NodeId) -> bool {
        self.dom.tag(id) == Some("input")
            && self
                .dom
                .attr(id, "type")
                .is_some_and(|t| t.eq_ignore_ascii_case("checkbox"))
    }

    fn emit_list_item_children(
        &self,
        li: NodeId,
        skip_input: Option<NodeId>,
        out: &mut Vec<Block>,
    ) {
        let mut inline_run: Vec<NodeId> = Vec::new();
        for &child in self.dom.children(li) {
            if Some(child) == skip_input {
                continue;
            }
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(_) => inline_run.push(child),
                DomNode::Document { children: sub } => {
                    self.flush_inline_run(&mut inline_run, false, out);
                    self.emit_children_blocks(sub, false, out);
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden(child) {
                        continue;
                    }
                    let tag = self.dom.tag(child).unwrap_or("");
                    if tag == "p" && skip_input.is_some() {
                        // Filter out the consumed checkbox inside the first <p>.
                        self.flush_inline_run(&mut inline_run, false, out);
                        let filtered: Vec<NodeId> = self
                            .dom
                            .children(child)
                            .iter()
                            .copied()
                            .filter(|&c| Some(c) != skip_input)
                            .collect();
                        self.emit_children_blocks(&filtered, false, out);
                    } else if Self::is_block_tag(tag) {
                        self.flush_inline_run(&mut inline_run, false, out);
                        self.emit_block_element(child, false, out);
                    } else {
                        inline_run.push(child);
                    }
                }
            }
        }
        self.flush_inline_run(&mut inline_run, false, out);
    }

    fn render_pre(&self, pre_id: NodeId) -> Option<String> {
        let raw = self.dom.collect_pre_text(pre_id);
        let body = raw.strip_suffix('\n').unwrap_or(&raw);
        if body.is_empty() {
            return None;
        }
        let fence = fence_for_body(body);
        let lang = self.extract_code_language(pre_id).unwrap_or_default();
        Some(format!("{fence}{lang}\n{body}\n{fence}"))
    }

    fn extract_code_language(&self, pre_id: NodeId) -> Option<String> {
        let code_class = self
            .dom
            .children(pre_id)
            .iter()
            .copied()
            .find(|&c| self.dom.tag(c) == Some("code") && !self.dom.is_hidden(c))
            .and_then(|c| self.dom.attr(c, "class"));
        let class_attr = code_class.or_else(|| self.dom.attr(pre_id, "class"))?;

        for token in class_attr.split_whitespace() {
            let lang = token
                .strip_prefix("language-")
                .or_else(|| token.strip_prefix("lang-"));
            if let Some(lang) = lang {
                let valid = !lang.is_empty()
                    && lang.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+' | b'#' | b'.')
                    })
                    && !lang.to_ascii_lowercase().starts_with("posto-");
                if valid {
                    return Some(lang.to_string());
                }
                return None;
            }
        }
        None
    }

    fn collect_inline_node(
        &self,
        id: NodeId,
        marks: Marks,
        in_link: bool,
        out: &mut Vec<InlineItem>,
    ) {
        match &self.dom.nodes[id] {
            DomNode::Ignored => {}
            DomNode::Text(t) => {
                let collapsed = collapse_whitespace(t);
                if !collapsed.is_empty() {
                    out.push(InlineItem::Text {
                        text: collapsed,
                        marks,
                    });
                }
            }
            DomNode::Document { children } => {
                for &c in children {
                    self.collect_inline_node(c, marks, in_link, out);
                }
            }
            DomNode::Element { .. } => {
                if self.dom.is_hidden(id) {
                    return;
                }
                match self.dom.tag(id).unwrap_or("") {
                    "br" => out.push(InlineItem::LineBreak),
                    "strong" | "b" => {
                        let next = Marks {
                            bold: true,
                            ..marks
                        };
                        for &c in self.dom.children(id) {
                            self.collect_inline_node(c, next, in_link, out);
                        }
                    }
                    "em" | "i" => {
                        let next = Marks {
                            italic: true,
                            ..marks
                        };
                        for &c in self.dom.children(id) {
                            self.collect_inline_node(c, next, in_link, out);
                        }
                    }
                    "del" | "s" => {
                        let next = Marks {
                            strike: true,
                            ..marks
                        };
                        for &c in self.dom.children(id) {
                            self.collect_inline_node(c, next, in_link, out);
                        }
                    }
                    "code" => {
                        let raw = self.dom.collect_code_text(id);
                        if !raw.is_empty() {
                            out.push(InlineItem::Code(raw));
                        }
                    }
                    "img" => {
                        if self.dom.is_surviving_image(id)
                            && let Some(src) = self.dom.attr(id, "src")
                        {
                            let alt = self
                                .dom
                                .attr(id, "alt")
                                .map(normalize_text_trimmed)
                                .unwrap_or_default();
                            out.push(InlineItem::Image {
                                url: src.trim().to_string(),
                                alt,
                            });
                        }
                    }
                    "a" => {
                        let mut link_children = Vec::new();
                        for &c in self.dom.children(id) {
                            self.collect_inline_node(c, marks, true, &mut link_children);
                        }
                        if !has_visible_inline_content(&link_children) {
                            return;
                        }
                        if !in_link
                            && let Some(href) = self.dom.attr(id, "href")
                            && is_allowed_link_url(href)
                        {
                            out.push(InlineItem::Link {
                                url: href.trim().to_string(),
                                children: link_children,
                            });
                        } else {
                            out.extend(link_children);
                        }
                    }
                    "input" => {
                        // Standalone checkbox inputs outside list items are omitted.
                    }
                    "p" | "div" | "section" | "article" | "header" | "footer" | "main"
                    | "center" | "address" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5"
                    | "h6" | "li" | "tr" => {
                        // Occurs inside data-table cells; separate from neighbours by a break.
                        if !out.is_empty() {
                            out.push(InlineItem::LineBreak);
                        }
                        for &c in self.dom.children(id) {
                            self.collect_inline_node(c, marks, in_link, out);
                        }
                        out.push(InlineItem::LineBreak);
                    }
                    _ => {
                        for &c in self.dom.children(id) {
                            self.collect_inline_node(c, marks, in_link, out);
                        }
                    }
                }
            }
        }
    }
}

fn normalize_list_item_blocks(blocks: Vec<Block>) -> Vec<String> {
    let mut collapsed = Vec::new();
    for block in blocks {
        match block {
            Block::Hr => {
                if !matches!(collapsed.last(), Some(Block::Hr)) {
                    collapsed.push(Block::Hr);
                }
            }
            Block::Rendered(s) if !s.is_empty() => collapsed.push(Block::Rendered(s)),
            Block::Rendered(_) => {}
        }
    }
    collapsed
        .into_iter()
        .map(|b| match b {
            Block::Hr => "---".to_string(),
            Block::Rendered(s) => s,
        })
        .collect()
}

fn format_list_item(marker: &str, indent: &str, blocks: &[String]) -> String {
    if blocks.is_empty() {
        return marker.trim_end().to_string();
    }

    let mut out = String::new();
    for (idx, block) in blocks.iter().enumerate() {
        if idx > 0 {
            let is_nested_list = block.starts_with("- ")
                || block.split_once(". ").is_some_and(|(num, _)| {
                    !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())
                });
            if is_nested_list {
                out.push('\n');
            } else {
                out.push_str("\n\n");
            }
        }
        for (line_idx, line) in block.lines().enumerate() {
            if line_idx > 0 {
                out.push('\n');
            }
            if idx == 0 && line_idx == 0 {
                out.push_str(marker);
                out.push_str(line);
            } else if line.is_empty() {
                // Keep blank continuation lines clean without trailing spaces.
            } else {
                out.push_str(indent);
                out.push_str(line);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Inline IR: Merging, Space Hoisting, Flanking & Emission
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Marks {
    bold: bool,
    italic: bool,
    strike: bool,
}

impl Marks {
    fn is_plain(self) -> bool {
        !self.bold && !self.italic && !self.strike
    }
}

#[derive(Clone, Debug)]
enum InlineItem {
    Text {
        text: String,
        marks: Marks,
    },
    Code(String),
    LineBreak,
    Link {
        url: String,
        children: Vec<InlineItem>,
    },
    Image {
        url: String,
        alt: String,
    },
}

fn has_visible_inline_content(items: &[InlineItem]) -> bool {
    items.iter().any(|item| match item {
        InlineItem::Text { text, .. } => !text.trim().is_empty(),
        InlineItem::Code(c) => !c.is_empty(),
        InlineItem::Image { .. } => true,
        InlineItem::Link { children, .. } => has_visible_inline_content(children),
        InlineItem::LineBreak => false,
    })
}

fn flatten_line_breaks(items: &mut [InlineItem]) {
    for item in items.iter_mut() {
        match item {
            InlineItem::LineBreak => {
                *item = InlineItem::Text {
                    text: " ".to_string(),
                    marks: Marks::default(),
                };
            }
            InlineItem::Link { children, .. } => flatten_line_breaks(children),
            _ => {}
        }
    }
}

fn normalize_inline_items(raw: Vec<InlineItem>) -> Vec<InlineItem> {
    let mut coalesced = normalize_inline_inner(raw);
    // Trim spaces around LineBreaks and at actual block edges.
    trim_around_breaks(&mut coalesced);
    coalesced
}

fn normalize_inline_inner(raw: Vec<InlineItem>) -> Vec<InlineItem> {
    // Step 1: recurse into links (hoisting boundary spaces outside the link),
    // drop empty text/code, merge adjacent identical marks/code.
    let mut merged: Vec<InlineItem> = Vec::with_capacity(raw.len());
    for item in raw {
        match item {
            InlineItem::Text { text, marks } => {
                if text.is_empty() {
                    continue;
                }
                if let Some(InlineItem::Text {
                    text: prev,
                    marks: prev_marks,
                }) = merged.last_mut()
                    && *prev_marks == marks
                {
                    if prev.ends_with(' ') && text.starts_with(' ') {
                        prev.push_str(&text[1..]);
                    } else {
                        prev.push_str(&text);
                    }
                } else {
                    merged.push(InlineItem::Text { text, marks });
                }
            }
            InlineItem::Code(code) => {
                if code.is_empty() {
                    continue;
                }
                if let Some(InlineItem::Code(prev)) = merged.last_mut() {
                    prev.push_str(&code);
                } else {
                    merged.push(InlineItem::Code(code));
                }
            }
            InlineItem::Link { url, children } => {
                let mut inner = normalize_inline_inner(children);
                let had_leading = inner.first().is_some_and(|item| {
                    matches!(item, InlineItem::Text { text, .. } if text.starts_with(' '))
                        || matches!(item, InlineItem::LineBreak)
                });
                let had_trailing = inner.last().is_some_and(|item| {
                    matches!(item, InlineItem::Text { text, .. } if text.ends_with(' '))
                        || matches!(item, InlineItem::LineBreak)
                });
                trim_around_breaks(&mut inner);
                if has_visible_inline_content(&inner) {
                    if had_leading {
                        push_plain_space(&mut merged);
                    }
                    merged.push(InlineItem::Link {
                        url,
                        children: inner,
                    });
                    if had_trailing {
                        push_plain_space(&mut merged);
                    }
                }
            }
            other => merged.push(other),
        }
    }

    // Step 2: move leading/trailing ASCII spaces outside emphasis delimiters; drop empty wrappers.
    let mut hoisted: Vec<InlineItem> = Vec::with_capacity(merged.len());
    for item in merged {
        match item {
            InlineItem::Text { text, marks } if !marks.is_plain() => {
                let trimmed = text.trim_matches(' ');
                if trimmed.is_empty() {
                    push_plain_space(&mut hoisted);
                    continue;
                }
                let had_leading = text.starts_with(' ');
                let had_trailing = text.ends_with(' ');
                if had_leading {
                    push_plain_space(&mut hoisted);
                }
                hoisted.push(InlineItem::Text {
                    text: trimmed.to_string(),
                    marks,
                });
                if had_trailing {
                    push_plain_space(&mut hoisted);
                }
            }
            other => hoisted.push(other),
        }
    }

    // Step 3: re-merge adjacent plain texts and collapse duplicate spaces across boundaries.
    let mut coalesced: Vec<InlineItem> = Vec::with_capacity(hoisted.len());
    for item in hoisted {
        match item {
            InlineItem::Text { text, marks } => {
                if text.is_empty() {
                    continue;
                }
                if let Some(InlineItem::Text {
                    text: prev,
                    marks: prev_marks,
                }) = coalesced.last_mut()
                {
                    if *prev_marks == marks {
                        if prev.ends_with(' ') && text.starts_with(' ') {
                            prev.push_str(&text[1..]);
                        } else {
                            prev.push_str(&text);
                        }
                        continue;
                    }
                    if prev.ends_with(' ') && text.starts_with(' ') {
                        let rest = text.trim_start_matches(' ');
                        if !rest.is_empty() {
                            coalesced.push(InlineItem::Text {
                                text: rest.to_string(),
                                marks,
                            });
                        }
                        continue;
                    }
                }
                coalesced.push(InlineItem::Text { text, marks });
            }
            other => coalesced.push(other),
        }
    }

    coalesced
}

fn push_plain_space(items: &mut Vec<InlineItem>) {
    if let Some(InlineItem::Text { text, marks }) = items.last_mut()
        && marks.is_plain()
    {
        if !text.ends_with(' ') {
            text.push(' ');
        }
        return;
    }
    items.push(InlineItem::Text {
        text: " ".to_string(),
        marks: Marks::default(),
    });
}

fn trim_around_breaks(items: &mut Vec<InlineItem>) {
    // Trim leading spaces right after LineBreaks and trailing spaces right before LineBreaks.
    let mut i = 0;
    while i < items.len() {
        if matches!(items[i], InlineItem::LineBreak) {
            if i > 0
                && let InlineItem::Text { text, marks } = &mut items[i - 1]
                && marks.is_plain()
            {
                let trimmed = text.trim_end_matches(' ');
                if trimmed.is_empty() {
                    items.remove(i - 1);
                    i -= 1;
                    continue;
                }
                if trimmed.len() != text.len() {
                    *text = trimmed.to_string();
                }
            }
            if i + 1 < items.len()
                && let InlineItem::Text { text, marks } = &mut items[i + 1]
                && marks.is_plain()
            {
                let trimmed = text.trim_start_matches(' ');
                if trimmed.is_empty() {
                    items.remove(i + 1);
                    continue;
                }
                if trimmed.len() != text.len() {
                    *text = trimmed.to_string();
                }
            }
        }
        i += 1;
    }

    // Trim leading/trailing spaces and LineBreaks at block edges.
    loop {
        match items.first_mut() {
            Some(InlineItem::LineBreak) => {
                items.remove(0);
            }
            Some(InlineItem::Text { text, marks }) if marks.is_plain() => {
                let trimmed = text.trim_start_matches(' ');
                if trimmed.is_empty() {
                    items.remove(0);
                } else {
                    if trimmed.len() != text.len() {
                        *text = trimmed.to_string();
                    }
                    break;
                }
            }
            _ => break,
        }
    }

    loop {
        match items.last_mut() {
            Some(InlineItem::LineBreak) => {
                items.pop();
            }
            Some(InlineItem::Text { text, marks }) if marks.is_plain() => {
                let trimmed = text.trim_end_matches(' ');
                if trimmed.is_empty() {
                    items.pop();
                } else {
                    if trimmed.len() != text.len() {
                        *text = trimmed.to_string();
                    }
                    break;
                }
            }
            _ => break,
        }
    }
}

fn is_word_char(c: char) -> bool {
    !c.is_whitespace() && !c.is_ascii_punctuation()
}

fn passes_star_flanking(inner: &str, prev_char: Option<char>, next_char: Option<char>) -> bool {
    let Some(first) = inner.chars().next() else {
        return false;
    };
    let Some(last) = inner.chars().last() else {
        return false;
    };
    if first.is_ascii_punctuation() && prev_char.is_some_and(is_word_char) {
        return false;
    }
    if last.is_ascii_punctuation() && next_char.is_some_and(is_word_char) {
        return false;
    }
    true
}

fn passes_underscore_flanking(
    inner: &str,
    prev_char: Option<char>,
    next_char: Option<char>,
) -> bool {
    if prev_char.is_some_and(|c| is_word_char(c) || c == '_') {
        return false;
    }
    if next_char.is_some_and(|c| is_word_char(c) || c == '_') {
        return false;
    }
    passes_star_flanking(inner, prev_char, next_char)
}

fn peek_next_char(rest: &[InlineItem]) -> Option<char> {
    let first = rest.first()?;
    match first {
        InlineItem::Text { text, .. } => escape_md_text(text, false).chars().next(),
        InlineItem::Code(_) => Some('`'),
        InlineItem::LineBreak => Some('\n'),
        InlineItem::Link { .. } => Some('['),
        InlineItem::Image { .. } => Some('!'),
    }
}

fn peek_next_is_star_delimited(rest: &[InlineItem]) -> bool {
    matches!(
        rest.first(),
        Some(InlineItem::Text { marks, .. }) if (marks.bold || marks.italic) && !marks.strike
    )
}

fn emit_inline_items(raw: Vec<InlineItem>, in_table_cell: bool) -> String {
    let items = normalize_inline_items(raw);
    let mut out = String::new();
    emit_inline_slice(&items, in_table_cell, &mut out);
    out
}

fn emit_inline_slice(items: &[InlineItem], in_table_cell: bool, out: &mut String) {
    let mut at_line_start = out.is_empty() || out.ends_with('\n');

    for (idx, item) in items.iter().enumerate() {
        match item {
            InlineItem::LineBreak => {
                if in_table_cell {
                    if !out.ends_with(' ') && !out.is_empty() {
                        out.push(' ');
                    }
                } else {
                    out.push_str("  \n");
                    at_line_start = true;
                }
            }
            InlineItem::Code(raw) => {
                emit_inline_code(raw, in_table_cell, out);
                at_line_start = false;
            }
            InlineItem::Image { url, alt } => {
                let alt_escaped = escape_md_text(alt, false);
                let dest = encode_md_destination(url, in_table_cell);
                let _ = write!(out, "![{alt_escaped}]({dest})");
                at_line_start = false;
            }
            InlineItem::Link { url, children } => {
                let mut label = String::new();
                emit_inline_slice(children, in_table_cell, &mut label);
                if !label.is_empty() {
                    let dest = encode_md_destination(url, in_table_cell);
                    let _ = write!(out, "[{label}]({dest})");
                    at_line_start = false;
                }
            }
            InlineItem::Text { text, marks } => {
                if marks.is_plain() {
                    out.push_str(&escape_md_text(text, at_line_start));
                    at_line_start = false;
                    continue;
                }

                let prev_char = out.chars().last();
                let rest = &items[idx + 1..];
                let next_char = peek_next_char(rest);
                let next_star = peek_next_is_star_delimited(rest);
                let inner = escape_md_text(text, false);

                let emitted = format_marked_text(&inner, *marks, prev_char, next_char, next_star);
                match emitted {
                    Some(wrapped) => out.push_str(&wrapped),
                    None => out.push_str(&escape_md_text(text, at_line_start)),
                }
                at_line_start = false;
            }
        }
    }
}

fn format_marked_text(
    inner: &str,
    marks: Marks,
    prev_char: Option<char>,
    next_char: Option<char>,
    next_star: bool,
) -> Option<String> {
    // If strike wraps bold/italic, inner emphasis is bordered by '~' (ASCII punct).
    let (emph_prev, emph_next, emph_next_star) = if marks.strike {
        (Some('~'), Some('~'), false)
    } else {
        (prev_char, next_char, next_star)
    };

    let emph_body = match (marks.bold, marks.italic) {
        (true, true) => {
            if emph_prev != Some('*')
                && emph_next != Some('*')
                && passes_star_flanking(inner, emph_prev, emph_next)
            {
                Some(format!("***{inner}***"))
            } else {
                None
            }
        }
        (true, false) => {
            if emph_prev != Some('*')
                && emph_next != Some('*')
                && passes_star_flanking(inner, emph_prev, emph_next)
            {
                Some(format!("**{inner}**"))
            } else {
                None
            }
        }
        (false, true) => {
            if emph_prev == Some('*') || emph_next_star {
                let effective_next = if emph_next_star { Some('*') } else { emph_next };
                if passes_underscore_flanking(inner, emph_prev, effective_next) {
                    Some(format!("_{inner}_"))
                } else {
                    None
                }
            } else if passes_star_flanking(inner, emph_prev, emph_next) {
                Some(format!("*{inner}*"))
            } else {
                None
            }
        }
        (false, false) => None,
    };

    if marks.strike {
        let candidate = emph_body.as_deref().unwrap_or(inner);
        if prev_char != Some('~')
            && next_char != Some('~')
            && passes_star_flanking(candidate, prev_char, next_char)
        {
            return Some(format!("~~{candidate}~~"));
        }
        // If strike itself cannot flank, try returning bold/italic directly with real neighbours.
        if marks.bold || marks.italic {
            return format_marked_text(
                inner,
                Marks {
                    strike: false,
                    ..marks
                },
                prev_char,
                next_char,
                next_star,
            );
        }
        return None;
    }

    emph_body
}

fn emit_inline_code(raw: &str, in_table_cell: bool, out: &mut String) {
    if raw.is_empty() {
        return;
    }
    let content: std::borrow::Cow<'_, str> = if in_table_cell && raw.contains('|') {
        std::borrow::Cow::Owned(raw.replace('|', "\\|"))
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    let ticks = longest_backtick_run(&content) + 1;
    let fence = "`".repeat(ticks);
    let all_spaces = content.bytes().all(|b| b == b' ');
    let pad = !all_spaces
        && (content.starts_with('`')
            || content.ends_with('`')
            || (content.starts_with(' ') && content.ends_with(' ')));
    out.push_str(&fence);
    if pad {
        out.push(' ');
    }
    out.push_str(&content);
    if pad {
        out.push(' ');
    }
    out.push_str(&fence);
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    use super::*;
    use crate::html;

    fn md_plain_text(md: &str) -> String {
        let opts =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        let mut out = String::new();
        for ev in Parser::new_ext(md, opts) {
            match ev {
                Event::Text(t) | Event::Code(t) => out.push_str(&t),
                Event::SoftBreak | Event::HardBreak => out.push('\n'),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn empty_whitespace_duplicate_blocks_and_divider_precedence() {
        assert_eq!(to_markdown("", MailRenderMode::Rich), "");
        assert_eq!(to_markdown("", MailRenderMode::Reader), "");
        assert_eq!(to_markdown(" \t\r\n ", MailRenderMode::Rich), "");
        assert_eq!(to_markdown(" \t\r\n ", MailRenderMode::Reader), "");
        assert_eq!(
            to_markdown("<p>A</p><p>A</p>", MailRenderMode::Rich),
            "A\n\nA"
        );
        assert_eq!(to_markdown("<hr>", MailRenderMode::Rich), "");
        assert_eq!(to_markdown("<hr><hr>", MailRenderMode::Rich), "");
        assert_eq!(
            to_markdown("<p>A</p><hr><hr><p>B</p>", MailRenderMode::Rich),
            "A\n\n---\n\nB"
        );
        assert_eq!(
            to_markdown(
                r#"<div style="background:#eef3f7;padding:16px"><hr></div>"#,
                MailRenderMode::Rich
            ),
            ""
        );
        let card_with_hidden_hr = to_markdown(
            r#"<div style="background:#eef3f7;padding:16px"><hr style="display:none"><p>Hi</p></div>"#,
            MailRenderMode::Rich,
        );
        assert!(
            card_with_hidden_hr.starts_with("> [!card]\n"),
            "{card_with_hidden_hr}"
        );
        assert!(
            card_with_hidden_hr.contains("> Hi"),
            "{card_with_hidden_hr}"
        );
    }

    #[test]
    fn css_cascade_shorthand_and_image_dimension_precedence() {
        let s1 = parse_inline_style("background-color:#ffffff; background:#16745e");
        assert_eq!(s1.bg_color.value, Some(Some("#16745e".to_string())));

        let s2 = parse_inline_style("background:#16745e; background-color:#ffffff");
        assert_eq!(s2.bg_color.value, Some(Some("#ffffff".to_string())));

        let s3 = parse_inline_style("background-color:#ffffff !important; background:#16745e");
        assert_eq!(s3.bg_color.value, Some(Some("#ffffff".to_string())));

        let s4 = parse_inline_style("background-color:#16745e; background-color:not-a-color");
        assert_eq!(s4.bg_color.value, Some(Some("#16745e".to_string())));

        let hero = to_markdown(
            r#"<img src="https://cdn.example/h.png" width="1" height="1" style="width:650px;height:200px" alt="Banner">"#,
            MailRenderMode::Rich,
        );
        assert!(hero.contains("```posto-image\n"), "{hero}");
        assert!(hero.contains(r#""width":650"#), "{hero}");

        let tracker = to_markdown(
            r#"<img src="https://cdn.example/t.png" width="650" height="200" style="width:1px;height:1px">"#,
            MailRenderMode::Rich,
        );
        assert_eq!(tracker, "");

        let max_w_hero = to_markdown(
            r#"<img src="https://cdn.example/h2.png" width="650" style="width:100%;max-width:650px;height:auto">"#,
            MailRenderMode::Rich,
        );
        assert!(max_w_hero.contains("```posto-image\n"), "{max_w_hero}");
        assert!(max_w_hero.contains(r#""width":650"#), "{max_w_hero}");
    }

    #[test]
    fn hidden_preheaders_filler_and_font_size_zero_consent_matrix() {
        let hidden_html = concat!(
            r#"<div style="display:none">D1</div>"#,
            r#"<div style="display:none !important">D2</div>"#,
            r#"<div style="visibility:hidden">V1</div>"#,
            r#"<div style="opacity:0">O1</div>"#,
            r#"<div style="max-height:0;overflow:hidden">M1</div>"#,
            r#"<div style="mso-hide:all">MSO</div>"#,
            r#"<div hidden>H1</div>"#,
            r#"<td>&nbsp;&#847;&zwnj;&#173;&#8203;</td>"#,
            r#"<div style="font-size:0">ZeroText</div>"#,
            r#"<p>Visible</p>"#,
        );
        assert_eq!(html::render_mail(hidden_html, false).markdown, "Visible");
        assert_eq!(html::render_reader(hidden_html, false).markdown, "Visible");

        let banner_wrap = r#"<div style="font-size:0"><img src="https://x.example/banner.png" width="650" alt="Promo"></div>"#;
        let allowed = html::render_mail(banner_wrap, true);
        assert!(!allowed.had_remote);
        assert!(
            allowed.markdown.contains("```posto-image\n")
                && allowed.markdown.contains("https://x.example/banner.png"),
            "{}",
            allowed.markdown
        );

        let blocked = html::render_mail(banner_wrap, false);
        assert!(blocked.had_remote);
        assert_eq!(blocked.markdown, "");
    }

    #[test]
    fn tracking_pixels_empty_links_image_links_and_multi_link_blocks() {
        assert_eq!(
            to_markdown(
                r#"<img src="https://x.example/p.gif" width="1" height="1">"#,
                MailRenderMode::Rich
            ),
            ""
        );
        assert_eq!(
            to_markdown(
                r#"<a href="https://x.example"><img src="https://x.example/p.gif" width="1" height="1"></a>"#,
                MailRenderMode::Rich
            ),
            ""
        );

        let img_link = to_markdown(
            r#"<a href="https://x.example" style="background:#16745e"><img src="https://x.example/hero.png" width="650" alt="Hero"></a>"#,
            MailRenderMode::Rich,
        );
        assert!(
            !img_link.contains("posto-button"),
            "image link must not render as posto-button: {img_link}"
        );
        assert!(img_link.contains("```posto-image\n"), "{img_link}");
        assert!(
            img_link.contains(r#""link":"https://x.example""#),
            "{img_link}"
        );

        let multi = to_markdown(
            r#"<p><a style="background:#16745e" href="https://a.example">One</a> <a style="background:#16745e" href="https://b.example">Two</a></p>"#,
            MailRenderMode::Rich,
        );
        assert!(
            !multi.contains("posto-button"),
            "multi-link block must not render as CTA button: {multi}"
        );
        assert_eq!(
            multi,
            "[One](<https://a.example>) [Two](<https://b.example>)"
        );
    }

    #[test]
    fn rich_block_overlap_precedence_and_semantic_html5_containers() {
        // Tinted <div> containing 1 styled CTA <a> -> posto-button (not card).
        let cta_in_tinted = to_markdown(
            r#"<div style="background:#eef3f7;padding:16px"><a style="background:#16745e" href="https://x.example">Act</a></div>"#,
            MailRenderMode::Rich,
        );
        assert!(
            cta_in_tinted.contains("```posto-button\n"),
            "{cta_in_tinted}"
        );
        assert!(!cta_in_tinted.contains("[!card]"), "{cta_in_tinted}");

        // Tinted 12px <div> with prose -> [!card] (not footnote).
        let tinted_small = to_markdown(
            r#"<div style="background:#eef3f7;font-size:12px"><p>Notice</p></div>"#,
            MailRenderMode::Rich,
        );
        assert!(tinted_small.starts_with("> [!card]\n"), "{tinted_small}");
        assert!(!tinted_small.contains("[!footnote]"), "{tinted_small}");

        // <small> and <footer> through html::render_mail vs html::render_reader.
        let small_rich = html::render_mail("<small>Terms</small>", false).markdown;
        assert!(small_rich.starts_with("> [!footnote]\n"), "{small_rich}");
        assert!(small_rich.contains("> Terms"), "{small_rich}");
        assert_eq!(
            html::render_reader("<small>Terms</small>", false).markdown,
            "Terms"
        );

        let footer_rich = html::render_mail("<footer>Unsub</footer>", false).markdown;
        assert!(footer_rich.starts_with("> [!footnote]\n"), "{footer_rich}");
        assert!(footer_rich.contains("> Unsub"), "{footer_rich}");
        assert_eq!(
            html::render_reader("<footer>Unsub</footer>", false).markdown,
            "Unsub"
        );

        // <section hidden> dropped in BOTH render_mail and render_reader.
        assert_eq!(
            html::render_mail("<section hidden><p>Secret</p></section>", false).markdown,
            ""
        );
        assert_eq!(
            html::render_reader("<section hidden><p>Secret</p></section>", false).markdown,
            ""
        );

        // <article> card in render_mail, flat in render_reader.
        let article_html = r#"<article style="background:#eef;padding:12px"><p>Card</p></article>"#;
        let article_rich = html::render_mail(article_html, false).markdown;
        assert!(article_rich.starts_with("> [!card]\n"), "{article_rich}");
        assert!(article_rich.contains("> Card"), "{article_rich}");
        assert_eq!(html::render_reader(article_html, false).markdown, "Card");
    }

    #[test]
    fn surface_eligibility_and_nested_surface_flattening() {
        // 0 eligible cards.
        assert_eq!(to_markdown("<p>Plain</p>", MailRenderMode::Rich), "Plain");

        // 1 eligible card.
        let one = to_markdown(
            r#"<div style="background:#eef;padding:12px"><p>One</p></div>"#,
            MailRenderMode::Rich,
        );
        assert_eq!(one.matches("> [!card]").count(), 1, "{one}");

        // 2 eligible top-level cards.
        let two = to_markdown(
            r#"<div style="background:#eef;padding:12px"><p>One</p></div><div style="background:#efe;padding:12px"><p>Two</p></div>"#,
            MailRenderMode::Rich,
        );
        assert_eq!(two.matches("> [!card]").count(), 2, "{two}");

        // Nested card inside card is flattened.
        let nested = to_markdown(
            r#"<div style="background:#eef;padding:12px"><p>Outer</p><div style="background:#fee;padding:12px"><p>Inner</p></div></div>"#,
            MailRenderMode::Rich,
        );
        assert_eq!(nested.matches("[!card]").count(), 1, "{nested}");
        assert!(
            nested.contains("> Outer") && nested.contains("> Inner"),
            "{nested}"
        );

        // Card inside blockquote or li is flattened.
        let in_bq = to_markdown(
            r#"<blockquote><div style="background:#eef;padding:12px"><p>Quoted</p></div></blockquote>"#,
            MailRenderMode::Rich,
        );
        assert!(!in_bq.contains("[!card]"), "{in_bq}");
        assert_eq!(in_bq, "> Quoted");

        let in_li = to_markdown(
            r#"<ul><li><div style="background:#eef;padding:12px"><p>Item</p></div></li></ul>"#,
            MailRenderMode::Rich,
        );
        assert!(!in_li.contains("[!card]"), "{in_li}");
        assert_eq!(in_li, "- Item");

        // Card <table> containing nested 1x1 bulletproof CTA <table> emits [!card] with posto-button.
        let card_with_cta = to_markdown(
            r##"<table style="background:#f3f6f9;border-radius:8px"><tr><td style="padding:16px"><h3>Deal</h3><p>Save now</p><table><tr><td bgcolor="#16745e"><a href="https://x.example/go">Claim</a></td></tr></table></td></tr></table>"##,
            MailRenderMode::Rich,
        );
        assert_eq!(
            card_with_cta.matches("> [!card]").count(),
            1,
            "{card_with_cta}"
        );
        assert!(
            card_with_cta.contains("> ```posto-button"),
            "{card_with_cta}"
        );
        assert!(
            card_with_cta.contains(r#""label":"Claim""#),
            "{card_with_cta}"
        );
    }

    #[test]
    fn full_newsletter_fixture_rich_vs_reader() {
        let newsletter = concat!(
            r#"<table style="display:none"><tr><td>Preheader secret</td></tr></table>"#,
            r#"<div hidden>Hidden note</div>"#,
            r#"<img src="https://track.example/pixel.gif" width="1" height="1">"#,
            r#"<table width="100%" role="presentation"><tr><td>"#,
            r#"<table width="650"><tr><td>"#,
            r#"<a href="https://news.example/story"><img src="https://cdn.example/hero.jpg" alt="Hero Banner" width="650" style="border-radius:12px"></a>"#,
            r#"</td></tr><tr><td>"#,
            r#"<h1>Weekly Dispatch</h1>"#,
            r#"<p>Plans start at <strong>$29.99</strong> today.</p>"#,
            r#"<p><a href="https://news.example/subscribe" style="background:#16745e;color:#fff;padding:10px 20px">Subscribe</a></p>"#,
            r#"</td></tr><tr><td>"#,
            r#"<table style="background:#f3f6f9;border-radius:8px"><tr><td style="padding:16px">"#,
            r#"<h3>Card One</h3><p>Read the <a href="https://news.example/a">full report</a>.</p>"#,
            r#"</td></tr></table>"#,
            r#"</td></tr><tr><td><hr></td></tr><tr><td>"#,
            r#"<h2>Featured Offer</h2>"#,
            r##"<table><tr><td bgcolor="#0f62fe"><a href="https://news.example/offer">Explore</a></td></tr></table>"##,
            r#"</td></tr><tr><td>"#,
            r#"<table style="border:1px solid #d4e4ee;border-radius:8px"><tr><td style="padding:16px">"#,
            r#"<h3>Card Two</h3><p>Limited release.</p>"#,
            r##"<table><tr><td bgcolor="#16745e"><a href="https://news.example/claim">Claim Seat</a></td></tr></table>"##,
            r#"</td></tr></table>"#,
            r#"</td></tr><tr><td><hr></td></tr><tr><td style="font-size:12px">"#,
            r#"You received this email. <a href="https://news.example/unsub">Unsubscribe</a>"#,
            r#"</td></tr></table>"#,
            r#"</td></tr></table>"#,
        );

        let rich = html::render_mail(newsletter, true).markdown;
        let expected_rich = concat!(
            "```posto-image\n",
            r#"{"url":"https://cdn.example/hero.jpg","alt":"Hero Banner","link":"https://news.example/story","width":650,"rounded":true}"#,
            "\n```\n\n",
            "# Weekly Dispatch\n\n",
            r"Plans start at **\$29\.99** today\.",
            "\n\n",
            "```posto-button\n",
            r##"{"label":"Subscribe","url":"https://news.example/subscribe","bg":"#16745e"}"##,
            "\n```\n\n",
            "> [!card]\n",
            ">\n",
            "> ### Card One\n",
            ">\n",
            r"> Read the [full report](<https://news.example/a>)\.",
            "\n\n",
            "---\n\n",
            "## Featured Offer\n\n",
            "```posto-button\n",
            r##"{"label":"Explore","url":"https://news.example/offer","bg":"#0f62fe"}"##,
            "\n```\n\n",
            "> [!card]\n",
            ">\n",
            "> ### Card Two\n",
            ">\n",
            r"> Limited release\.",
            "\n>\n",
            "> ```posto-button\n",
            r##"> {"label":"Claim Seat","url":"https://news.example/claim","bg":"#16745e"}"##,
            "\n> ```\n\n",
            "---\n\n",
            "> [!footnote]\n",
            ">\n",
            r"> You received this email\. [Unsubscribe](<https://news.example/unsub>)",
        );
        assert_eq!(rich, expected_rich);

        let reader = html::render_reader(newsletter, true).markdown;
        let expected_reader = concat!(
            "[![Hero Banner](<https://cdn.example/hero.jpg>)](<https://news.example/story>)\n\n",
            "# Weekly Dispatch\n\n",
            r"Plans start at **\$29\.99** today\.",
            "\n\n",
            "[Subscribe](<https://news.example/subscribe>)\n\n",
            "### Card One\n\n",
            r"Read the [full report](<https://news.example/a>)\.",
            "\n\n",
            "---\n\n",
            "## Featured Offer\n\n",
            "[Explore](<https://news.example/offer>)\n\n",
            "### Card Two\n\n",
            r"Limited release\.",
            "\n\n",
            "[Claim Seat](<https://news.example/claim>)\n\n",
            "---\n\n",
            r"You received this email\. [Unsubscribe](<https://news.example/unsub>)",
        );
        assert_eq!(reader, expected_reader);
    }

    #[test]
    fn real_data_tables_vs_layout_tables() {
        let th_one_row = "<table><tr><th>Item</th><th>Price</th></tr></table>";
        assert_eq!(
            to_markdown(th_one_row, MailRenderMode::Rich),
            "| Item | Price |\n| --- | --- |"
        );

        let th_two_rows =
            "<table><tr><th>Item</th><th>Qty</th></tr><tr><td>Apples</td><td>3</td></tr></table>";
        assert_eq!(
            to_markdown(th_two_rows, MailRenderMode::Rich),
            "| Item | Qty |\n| --- | --- |\n| Apples | 3 |"
        );

        let scalar_2x2 =
            "<table><tr><td>A</td><td>B</td></tr><tr><td>1</td><td>2</td></tr></table>";
        assert_eq!(
            to_markdown(scalar_2x2, MailRenderMode::Rich),
            "| A | B |\n| --- | --- |\n| 1 | 2 |"
        );

        let presentation = r#"<table role="presentation"><tr><td>A</td><td>B</td></tr><tr><td>1</td><td>2</td></tr></table>"#;
        let pres_out = to_markdown(presentation, MailRenderMode::Rich);
        assert!(!pres_out.contains("| --- |"), "{pres_out}");
        assert_eq!(pres_out, "A\n\nB\n\n1\n\n2");

        let with_heading = "<table><tr><td><h2>Title</h2></td><td>Side</td></tr><tr><td>1</td><td>2</td></tr></table>";
        let head_out = to_markdown(with_heading, MailRenderMode::Rich);
        assert!(!head_out.contains("| --- |"), "{head_out}");
        assert!(head_out.contains("## Title"), "{head_out}");
    }

    #[test]
    fn nested_lists_marker_width_indentation_and_checkboxes() {
        let ul_nested = "<ul><li>Parent<ul><li>Child</li></ul></li></ul>";
        assert_eq!(
            to_markdown(ul_nested, MailRenderMode::Rich),
            "- Parent\n  - Child"
        );

        let ol_nested = "<ol><li>First<ul><li>Sub</li></ul></li></ol>";
        assert_eq!(
            to_markdown(ol_nested, MailRenderMode::Rich),
            "1. First\n   - Sub"
        );

        let mut ol_ten = String::from("<ol>");
        for i in 1..=9 {
            let _ = write!(ol_ten, "<li>Item {i}</li>");
        }
        ol_ten.push_str("<li>Item 10<ul><li>Deep</li></ul></li></ol>");
        let out_ten = to_markdown(&ol_ten, MailRenderMode::Rich);
        assert!(
            out_ten.contains("10. Item 10\n    - Deep"),
            "item 10 nested list must use 4-space indent:\n{out_ten}"
        );
        // Verify pulldown_cmark nests Deep inside item 10's list rather than closing <ol>.
        let mut list_depth = 0usize;
        let mut deep_depth = 0usize;
        for ev in Parser::new(&out_ten) {
            match ev {
                Event::Start(Tag::List(_)) => list_depth += 1,
                Event::End(TagEnd::List(_)) => list_depth -= 1,
                Event::Text(t) if t.as_ref() == "Deep" => deep_depth = list_depth,
                _ => {}
            }
        }
        assert_eq!(deep_depth, 2, "Deep must be nested at depth 2:\n{out_ten}");

        let tasks = r#"<ul><li><input type="checkbox" checked>Done</li><li><input type="checkbox">Todo</li></ul>"#;
        assert_eq!(
            html::render_mail(tasks, false).markdown,
            "- [x] Done\n- [ ] Todo"
        );
    }

    #[test]
    fn pre_newline_preservation_and_fence_info_string_anti_spoofing() {
        let extract_code_block = |md: &str| -> (Option<String>, String) {
            let mut lang = None;
            let mut text = String::new();
            let mut in_code = false;
            for ev in Parser::new(md) {
                match ev {
                    Event::Start(Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(l))) => {
                        in_code = true;
                        lang = (!l.is_empty()).then(|| l.to_string());
                    }
                    Event::End(TagEnd::CodeBlock) => in_code = false,
                    Event::Text(t) if in_code => text.push_str(&t),
                    _ => {}
                }
            }
            (lang, text.strip_suffix('\n').unwrap_or(&text).to_string())
        };

        for (input, expected) in [
            ("<pre>x</pre>", "x"),
            ("<pre>\nx</pre>", "x"),
            ("<pre>\n\nx</pre>", "\nx"),
            ("<pre>x\n</pre>", "x"),
            ("<pre>x\n\n</pre>", "x\n"),
            ("<pre><code>\nx</code></pre>", "\nx"),
            ("<pre>\n<code>x</code></pre>", "x"),
        ] {
            let md = html::render_mail(input, false).markdown;
            let (_, payload) = extract_code_block(&md);
            assert_eq!(payload, expected, "input={input:?}, md={md:?}");
        }

        assert_eq!(html::render_mail("<pre>\n</pre>", false).markdown, "");

        let spoof_posto =
            r#"<pre><code class="language-posto-button">{"label":"Fake"}</code></pre>"#;
        let md_spoof = html::render_mail(spoof_posto, false).markdown;
        let (lang_spoof, _) = extract_code_block(&md_spoof);
        assert_eq!(
            lang_spoof, None,
            "posto-* language must be stripped: {md_spoof}"
        );

        let spoof_tick = r#"<pre><code class="language-x`">```posto-button
{"label":"Fake","url":"https://evil.example","bg":null}
```</code></pre>"#;
        let md_tick = html::render_mail(spoof_tick, false).markdown;
        assert!(
            md_tick.starts_with("````\n"),
            "unsafe backtick lang must be omitted: {md_tick}"
        );
        let mut fenced_langs = Vec::new();
        for ev in Parser::new(&md_tick) {
            if let Event::Start(Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(l))) = ev {
                fenced_langs.push(l.to_string());
            }
        }
        assert_eq!(
            fenced_langs,
            vec![String::new()],
            "must never produce posto-button block: {md_tick}"
        );

        let triple_inside = "<pre>a\n```\nb</pre>";
        let md_triple = html::render_mail(triple_inside, false).markdown;
        assert!(md_triple.starts_with("````\n"), "{md_triple}");
        assert_eq!(extract_code_block(&md_triple).1, "a\n```\nb");
    }

    #[test]
    fn inline_code_padding_and_emphasis_merging_flanking() {
        assert_eq!(to_markdown("<code></code>", MailRenderMode::Rich), "");
        assert_eq!(to_markdown("<code> </code>", MailRenderMode::Rich), "` `");
        assert_eq!(to_markdown("<code>  </code>", MailRenderMode::Rich), "`  `");
        assert_eq!(
            to_markdown("<code>`a`</code>", MailRenderMode::Rich),
            "`` `a` ``"
        );
        assert_eq!(
            to_markdown("<code> x </code>", MailRenderMode::Rich),
            "`  x  `"
        );
        assert_eq!(to_markdown("<code> x</code>", MailRenderMode::Rich), "` x`");
        assert_eq!(to_markdown("<code>x </code>", MailRenderMode::Rich), "`x `");

        assert_eq!(
            to_markdown("<p>x<strong> padded </strong>y</p>", MailRenderMode::Rich),
            "x **padded** y"
        );

        let merged = to_markdown(
            "<p><strong>a</strong><strong>b</strong></p>",
            MailRenderMode::Rich,
        );
        assert_eq!(merged, "**ab**");
        let events: Vec<Event<'_>> = Parser::new(&merged).collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Start(Tag::Strong))),
            "{events:?}"
        );
        assert_eq!(md_plain_text(&merged), "ab");

        let punct = to_markdown("<p>a<strong>!</strong>b</p>", MailRenderMode::Rich);
        assert_eq!(punct, r"a\!b");
        assert_eq!(md_plain_text(&punct), "a!b");

        let open_punct = to_markdown("<p>a<strong>!x</strong></p>", MailRenderMode::Rich);
        assert_eq!(open_punct, r"a\!x");
        assert_eq!(md_plain_text(&open_punct), "a!x");

        let close_punct = to_markdown("<p><strong>x!</strong>b</p>", MailRenderMode::Rich);
        assert_eq!(close_punct, r"x\!b");
        assert_eq!(md_plain_text(&close_punct), "x!b");

        let abut = to_markdown("<p><strong>a</strong><em>b</em></p>", MailRenderMode::Rich);
        assert_eq!(
            md_plain_text(&abut),
            "ab",
            "abutting bold+italic leaked markers: {abut}"
        );
        assert!(!md_plain_text(&abut).contains('*'), "{abut}");
        assert!(!md_plain_text(&abut).contains('_'), "{abut}");
    }

    #[test]
    fn anti_spoofing_escaping_entities_math_destinations_and_blockquotes() {
        let math_ent = to_markdown("<p>&amp;copy; $29.99 and $10.00</p>", MailRenderMode::Rich);
        assert!(math_ent.contains(r"\&copy;"), "{math_ent}");
        assert!(math_ent.contains(r"\$29\.99"), "{math_ent}");
        assert!(math_ent.contains(r"\$10\.00"), "{math_ent}");
        assert_eq!(md_plain_text(&math_ent), "&copy; $29.99 and $10.00");

        let bad_link = to_markdown(
            r#"<a href="file:///x">https://example.com</a>"#,
            MailRenderMode::Rich,
        );
        assert!(bad_link.contains(r"https\://example\.com"), "{bad_link}");
        assert!(!bad_link.contains("file://"), "{bad_link}");

        let spoof_img = to_markdown(
            "<p>![x](http://127.0.0.1:9/p.png)</p>",
            MailRenderMode::Rich,
        );
        assert_eq!(spoof_img, r"\!\[x\]\(http\://127\.0\.0\.1\:9/p\.png\)");
        assert_eq!(md_plain_text(&spoof_img), "![x](http://127.0.0.1:9/p.png)");

        let query_link = to_markdown(
            r#"<a href="https://example.com/?a=1&amp;copy=2">go</a>"#,
            MailRenderMode::Rich,
        );
        assert_eq!(query_link, "[go](<https://example.com/?a=1&amp;copy=2>)");
        let mut parsed_dest = None;
        for ev in Parser::new(&query_link) {
            if let Event::Start(Tag::Link { dest_url, .. }) = ev {
                parsed_dest = Some(dest_url.to_string());
            }
        }
        assert_eq!(
            parsed_dest.as_deref(),
            Some("https://example.com/?a=1&copy=2")
        );

        let bq = to_markdown(
            "<blockquote><p>[!card]</p><p>Body</p></blockquote>",
            MailRenderMode::Rich,
        );
        assert!(
            bq.starts_with(r"> \[") && !bq.starts_with("> [!card]"),
            "blockquote must escape leading [!: {bq}"
        );
        assert_eq!(md_plain_text(&bq), "[!card]Body");
    }

    #[test]
    fn css_padding_border_radius_and_color_parsers() {
        let p_card = parse_inline_style("padding: 12px 16px");
        assert!(p_card.has_card_padding());
        let p_override = parse_inline_style("padding: 16px; padding-left: 4px");
        assert!(!p_override.has_card_padding());
        let p_imp =
            parse_inline_style("padding-left: 12px !important; padding: 12px 12px 12px 4px");
        assert!(p_imp.has_card_padding());

        let b_solid = parse_inline_style("border: 1px solid #d4e4ee");
        assert!(b_solid.has_visible_border());
        let b_reset = parse_inline_style("border: 1px solid #d4e4ee; border: 0");
        assert!(!b_reset.has_visible_border());
        let b_side = parse_inline_style("border: none; border-bottom: 2px dashed #333");
        assert!(b_side.has_visible_border());

        let r_slash = parse_inline_style("border-radius: 8px / 4px");
        assert!(r_slash.has_border_radius());
        let r_zero = parse_inline_style("border-radius: 8px; border-radius: 0");
        assert!(!r_zero.has_border_radius());

        assert_eq!(parse_hex_color("#abc").as_deref(), Some("#aabbcc"));
        assert_eq!(parse_hex_color("#16745E80").as_deref(), Some("#16745e"));
        assert_eq!(parse_hex_color("#16745e00"), None);
        assert_eq!(
            parse_hex_color("rgb(22, 116, 94)").as_deref(),
            Some("#16745e")
        );
        assert_eq!(parse_hex_color("rgba(22, 116, 94, 0)"), None);
        assert_eq!(parse_hex_color("white").as_deref(), Some("#ffffff"));
        assert_eq!(parse_hex_color("black").as_deref(), Some("#000000"));
        assert_eq!(parse_hex_color("transparent"), None);
        assert!(is_neutral_surface_color("#ffffff"));
        assert!(is_neutral_surface_color("#fefefe"));
        assert!(is_neutral_surface_color("#fdfdfd"));
        assert!(!is_neutral_surface_color("#f3f6f9"));
    }

    #[test]
    fn data_table_pipe_escaping_breaks_and_short_row_padding() {
        let html = concat!(
            "<table>",
            "<tr><th>Key</th><th>Value</th><th>Note</th></tr>",
            "<tr><td>a|b</td><td><code>x|y</code><br>line2</td></tr>",
            "</table>",
        );
        let md = to_markdown(html, MailRenderMode::Rich);
        assert_eq!(
            md,
            "| Key | Value | Note |\n| --- | --- | --- |\n| a\\|b | `x\\|y` line2 |  |"
        );
    }

    #[test]
    fn unicode_css_dimensions_do_not_panic() {
        assert_eq!(parse_px("€"), None);
        assert_eq!(parse_px("12€"), None);
        assert_eq!(parse_px("12PX"), Some(12.0));

        let rendered = html::render_mail(r#"<p style="font-size:€">Body</p>"#, true);
        assert_eq!(rendered.markdown, "Body");
        assert!(!rendered.had_remote);

        let mixed = html::render_mail(
            r#"<div style="padding:€;border-radius:10€;width:€"><p>Safe</p></div>"#,
            false,
        );
        assert_eq!(mixed.markdown, "Safe");
    }

    #[test]
    fn invalid_css_declaration_does_not_override_valid_hidden_value() {
        assert_eq!(
            html::render_mail(
                r#"<div style="display:none;display:garbage">Secret</div><p>Body</p>"#,
                false
            )
            .markdown,
            "Body"
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="visibility:hidden;visibility:bogus">Secret</div><p>Body</p>"#,
                false
            )
            .markdown,
            "Body"
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="mso-hide:all;mso-hide:bogus">Secret</div><p>Body</p>"#,
                false
            )
            .markdown,
            "Body"
        );
        // Valid later overrides still work unless earlier was !important.
        assert_eq!(
            html::render_mail(
                r#"<div style="display:none;display:block">Shown</div>"#,
                false
            )
            .markdown,
            "Shown"
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="display:none !important;display:block">Hidden</div><p>Body</p>"#,
                false
            )
            .markdown,
            "Body"
        );
    }

    #[test]
    fn link_boundary_whitespace_is_preserved() {
        let md = to_markdown(
            r#"<p>Hello<a href="https://example.com"> world </a>today</p>"#,
            MailRenderMode::Rich,
        );
        assert_eq!(md, "Hello [world](<https://example.com>) today");
        assert_eq!(md_plain_text(&md), "Hello world today");

        let bold_link = to_markdown(
            r#"<p>Hello<a href="https://example.com"><strong> world </strong></a>today</p>"#,
            MailRenderMode::Rich,
        );
        assert_eq!(bold_link, "Hello [**world**](<https://example.com>) today");
        assert_eq!(md_plain_text(&bold_link), "Hello world today");

        // Spaces at actual block boundaries are still trimmed.
        assert_eq!(
            to_markdown(
                r#"<p><a href="https://example.com"> world </a></p>"#,
                MailRenderMode::Rich
            ),
            "[world](<https://example.com>)"
        );
    }

    #[test]
    fn data_table_semantic_block_boundaries_preserve_spacing() {
        let html = "<table><tr><th>A</th><th>B</th></tr><tr><td><section>one</section><section>two</section></td><td><article>foo</article><address>bar</address></td></tr></table>";
        let md = to_markdown(html, MailRenderMode::Rich);
        assert_eq!(md, "| A | B |\n| --- | --- |\n| one two | foo bar |");
    }

    #[test]
    fn invalid_overflow_global_keyword_pair_preserves_hidden_value() {
        let html = r#"<div style="max-height:0;overflow:hidden;overflow:inherit initial">Secret</div><p>Body</p>"#;
        assert_eq!(html::render_mail(html, false).markdown, "Body");
        assert_eq!(html::render_reader(html, false).markdown, "Body");

        // Mixing a valid axis keyword with a global keyword is also invalid.
        let mixed = r#"<div style="max-height:0;overflow:hidden;overflow:hidden inherit">Secret</div><p>Body</p>"#;
        assert_eq!(html::render_mail(mixed, false).markdown, "Body");

        // A valid two-axis pair still overrides hidden.
        let valid_pair =
            r#"<div style="max-height:0;overflow:hidden;overflow:hidden visible">Shown</div>"#;
        assert_eq!(html::render_mail(valid_pair, false).markdown, "Shown");
    }

    #[test]
    fn valid_display_multi_keyword_overrides_none() {
        let html = r#"<div style="display:none;display:inline flow">Body</div>"#;
        assert_eq!(html::render_mail(html, false).markdown, "Body");
        assert_eq!(html::render_reader(html, false).markdown, "Body");

        assert_eq!(
            html::render_mail(
                r#"<div style="display:none;display:block flow-root">Shown</div>"#,
                false
            )
            .markdown,
            "Shown"
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="display:none;display:inline list-item">Item</div>"#,
                false
            )
            .markdown,
            "Item"
        );

        // Invalid multi-keyword combinations must not override display:none.
        for bad in [
            "none block",
            "inline garbage",
            "block block",
            "inherit block",
        ] {
            let input =
                format!(r#"<div style="display:none;display:{bad}">Secret</div><p>Body</p>"#);
            assert_eq!(
                html::render_mail(&input, false).markdown,
                "Body",
                "invalid display `{bad}` must not override none"
            );
        }
    }
}
