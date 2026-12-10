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
    /// (`posto-button`, `posto-image`, `posto-icon-row`).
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
    /// Resolved CSS/HTML height in pixels, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// True when the image carries a positive CSS `border-radius`.
    pub rounded: bool,
    /// Optional non-neutral hex background colour (`#rrggbb`) for brand banner plates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
}

/// JSON payload for a `posto-icon-row` fenced code block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailIconRow {
    /// Ordered list of tiny icons to render horizontally.
    pub icons: Vec<MailIcon>,
}

/// Single icon entry inside a [`MailIconRow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailIcon {
    /// Allowed image URL (`http:`, `https:`, or non-SVG `data:image/`).
    pub url: String,
    /// Icon alt text.
    pub alt: String,
    /// Optional wrapping link URL (`http:`, `https:`, or `mailto:`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Resolved CSS/HTML width in pixels, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Resolved CSS/HTML height in pixels, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// True when the icon carries a positive CSS `border-radius`.
    pub rounded: bool,
}

/// Fenced code language for rendered CTA buttons.
pub const BUTTON_LANG: &str = "posto-button";

/// Fenced code language for rendered hero/banner images.
pub const IMAGE_LANG: &str = "posto-image";

/// Fenced code language for rendered horizontal icon rows.
pub const ICON_ROW_LANG: &str = "posto-icon-row";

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
        active_marks: Marks::default(),
        active_link: None,
        zero_font: false,
    };

    let mut blocks = Vec::new();
    ctx.emit_children_blocks(&children, true, &mut blocks);
    join_blocks(blocks, true)
}

/// Wraps plain `text` (stripped of at most one trailing `\n`) in a dynamic
/// backtick code fence with an empty info string so arbitrary plain text
/// renders safely as a literal block in `TextView::markdown`.
pub fn plain_text_code_fence(text: &str) -> String {
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body.is_empty() {
        return String::new();
    }
    let fence = fence_for_body(body);
    format!("{fence}\n{body}\n{fence}")
}

// ---------------------------------------------------------------------------
// Arena DOM & html5ever TreeSink
// ---------------------------------------------------------------------------

type NodeId = usize;

struct DomCache {
    hidden: Vec<Option<bool>>,
    visible_under_zero_font: Vec<Option<bool>>,
    css_divider: Vec<Option<bool>>,
    divider_disqualifier: Vec<Option<bool>>,
    visible_text: Vec<Option<bool>>,
    surviving_image: Vec<Option<bool>>,
    surviving_hr: Vec<Option<bool>>,
    visible_block: Vec<Option<bool>>,
    meaningful_content: Vec<Option<bool>>,
    #[cfg(test)]
    evals: usize,
}

impl DomCache {
    fn new(len: usize) -> Self {
        let pair_len = len * 2;
        Self {
            hidden: vec![None; pair_len],
            visible_under_zero_font: vec![None; pair_len],
            css_divider: vec![None; pair_len],
            divider_disqualifier: vec![None; pair_len],
            visible_text: vec![None; pair_len],
            surviving_image: vec![None; len],
            surviving_hr: vec![None; pair_len],
            visible_block: vec![None; pair_len],
            meaningful_content: vec![None; pair_len],
            #[cfg(test)]
            evals: 0,
        }
    }
}

struct Dom {
    nodes: Vec<DomNode>,
    styles: Vec<InlineStyle>,
    cache: RefCell<DomCache>,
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
        let nodes = self.state.into_inner().nodes;
        let styles: Vec<InlineStyle> = nodes
            .iter()
            .map(|node| match node {
                DomNode::Element { attrs, .. } => attrs
                    .iter()
                    .find(|(k, _)| k == "style")
                    .map(|(_, v)| parse_inline_style(v))
                    .unwrap_or_default(),
                _ => InlineStyle::default(),
            })
            .collect();
        let cache = RefCell::new(DomCache::new(nodes.len()));
        Dom {
            nodes,
            styles,
            cache,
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

    fn style(&self, id: NodeId) -> &InlineStyle {
        &self.styles[id]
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
        if self.is_hidden_direct(id, style) {
            return false;
        }
        let Some(src) = self.attr(id, "src") else {
            return false;
        };
        if !is_allowed_image_url(src) {
            return false;
        }
        let (w, h) = self.resolve_image_dims(id, style);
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

    #[allow(dead_code)]
    fn is_hidden(&self, id: NodeId) -> bool {
        self.is_hidden_in(id, false)
    }

    fn is_hidden_in(&self, id: NodeId, parent_zero_font: bool) -> bool {
        let Some(_) = self.tag(id) else {
            return false;
        };
        let slot = id * 2 + usize::from(parent_zero_font);
        if let Some(cached) = self.cache.borrow().hidden[slot] {
            return cached;
        }
        #[cfg(test)]
        {
            self.cache.borrow_mut().evals += 1;
        }
        let style = self.style(id);
        let hidden = if self.is_hidden_direct(id, style) {
            true
        } else {
            let eff = resolve_zero_font(parent_zero_font, style);
            if !eff {
                false
            } else {
                !self.subtree_has_visible_content_under_zero_font(id, style, parent_zero_font)
            }
        };
        self.cache.borrow_mut().hidden[slot] = Some(hidden);
        hidden
    }

    fn subtree_has_visible_content_under_zero_font(
        &self,
        id: NodeId,
        style: &InlineStyle,
        parent_zero_font: bool,
    ) -> bool {
        let slot = id * 2 + usize::from(parent_zero_font);
        if let Some(cached) = self.cache.borrow().visible_under_zero_font[slot] {
            return cached;
        }
        let visible = if (self.tag(id) == Some("img") && self.is_surviving_image(id))
            || self.tag(id) == Some("hr")
            || self.is_css_divider(id, style, parent_zero_font)
        {
            true
        } else {
            self.children_have_visible_content_under_zero_font(self.children(id))
        };
        self.cache.borrow_mut().visible_under_zero_font[slot] = Some(visible);
        visible
    }

    fn children_have_visible_content_under_zero_font(&self, children: &[NodeId]) -> bool {
        for &child in children {
            match &self.nodes[child] {
                DomNode::Element { .. } => {
                    let child_style = self.style(child);
                    if self.is_hidden_direct(child, child_style) {
                        continue;
                    }
                    let tag = self.tag(child);
                    if (tag == Some("img") && self.is_surviving_image(child))
                        || tag == Some("hr")
                        || self.is_css_divider(child, child_style, true)
                    {
                        return true;
                    }
                    if !resolve_zero_font(true, child_style) {
                        let has_content = match tag {
                            Some("pre") => {
                                let raw = self.collect_pre_text_in(child, false);
                                !raw.strip_suffix('\n').unwrap_or(&raw).is_empty()
                            }
                            Some("code") => !self.collect_code_text_in(child, false).is_empty(),
                            _ => {
                                self.has_visible_text_in(child, false)
                                    || self.subtree_has_surviving_image(child)
                                    || self.has_surviving_hr_descendant_in(child, false)
                            }
                        };
                        if has_content {
                            return true;
                        }
                    } else if self.subtree_has_visible_content_under_zero_font(
                        child,
                        child_style,
                        true,
                    ) {
                        return true;
                    }
                }
                DomNode::Document { .. } => {
                    if self.subtree_has_visible_content_under_zero_font(
                        child,
                        self.style(child),
                        true,
                    ) {
                        return true;
                    }
                }
                DomNode::Text(_) | DomNode::Ignored => {}
            }
        }
        false
    }

    fn is_css_divider(&self, id: NodeId, style: &InlineStyle, parent_zero_font: bool) -> bool {
        let slot = id * 2 + usize::from(parent_zero_font);
        if let Some(cached) = self.cache.borrow().css_divider[slot] {
            return cached;
        }
        #[cfg(test)]
        {
            self.cache.borrow_mut().evals += 1;
        }
        let result = self.compute_is_css_divider(id, style, parent_zero_font);
        self.cache.borrow_mut().css_divider[slot] = Some(result);
        result
    }

    fn compute_is_css_divider(
        &self,
        id: NodeId,
        style: &InlineStyle,
        parent_zero_font: bool,
    ) -> bool {
        if !matches!(self.tag(id), Some("p" | "div" | "td")) {
            return false;
        }
        if self.is_hidden_direct(id, style) {
            return false;
        }
        let has_horiz = style.borders[0].is_visible() || style.borders[2].is_visible();
        let has_vert = style.borders[1].is_visible() || style.borders[3].is_visible();
        if !has_horiz || has_vert {
            return false;
        }
        let eff_zero_font = resolve_zero_font(parent_zero_font, style);
        if self.has_visible_text_in(id, eff_zero_font) {
            return false;
        }
        if self.subtree_has_surviving_image(id) {
            return false;
        }
        !self.has_disqualifying_divider_descendant_in(id, eff_zero_font)
    }

    fn has_disqualifying_divider_descendant_in(&self, id: NodeId, zero_font: bool) -> bool {
        let slot = id * 2 + usize::from(zero_font);
        if let Some(cached) = self.cache.borrow().divider_disqualifier[slot] {
            return cached;
        }
        #[cfg(test)]
        {
            self.cache.borrow_mut().evals += 1;
        }
        let mut found = false;
        for &cur in self.children(id) {
            match &self.nodes[cur] {
                DomNode::Element { .. } => {
                    if self.is_hidden_in(cur, zero_font) {
                        continue;
                    }
                    if matches!(
                        self.tag(cur),
                        Some(
                            "hr" | "table"
                                | "ul"
                                | "ol"
                                | "blockquote"
                                | "h1"
                                | "h2"
                                | "h3"
                                | "h4"
                                | "h5"
                                | "h6"
                        )
                    ) {
                        found = true;
                        break;
                    }
                    let next_zf = resolve_zero_font(zero_font, self.style(cur));
                    if self.has_disqualifying_divider_descendant_in(cur, next_zf) {
                        found = true;
                        break;
                    }
                }
                DomNode::Document { .. } => {
                    if self.has_disqualifying_divider_descendant_in(cur, zero_font) {
                        found = true;
                        break;
                    }
                }
                DomNode::Text(_) | DomNode::Ignored => {}
            }
        }
        self.cache.borrow_mut().divider_disqualifier[slot] = Some(found);
        found
    }

    fn subtree_has_surviving_image(&self, id: NodeId) -> bool {
        if let Some(cached) = self.cache.borrow().surviving_image[id] {
            return cached;
        }
        let result = if self.tag(id) == Some("img") {
            self.is_surviving_image(id)
        } else {
            let mut found = false;
            for &child in self.children(id) {
                if self.tag(child).is_some() {
                    let child_style = self.style(child);
                    if self.is_hidden_direct(child, child_style) {
                        continue;
                    }
                    if self.subtree_has_surviving_image(child) {
                        found = true;
                        break;
                    }
                }
            }
            found
        };
        self.cache.borrow_mut().surviving_image[id] = Some(result);
        result
    }

    fn has_visible_text_in(&self, id: NodeId, zero_font: bool) -> bool {
        let slot = id * 2 + usize::from(zero_font);
        if let Some(cached) = self.cache.borrow().visible_text[slot] {
            return cached;
        }
        #[cfg(test)]
        {
            self.cache.borrow_mut().evals += 1;
        }
        let mut found = false;
        for &cur in self.children(id) {
            match &self.nodes[cur] {
                DomNode::Text(t) => {
                    if !zero_font && !normalize_text_trimmed(t).is_empty() {
                        found = true;
                        break;
                    }
                }
                DomNode::Element { .. } => {
                    if self.is_hidden_in(cur, zero_font) {
                        continue;
                    }
                    let next_zf = resolve_zero_font(zero_font, self.style(cur));
                    if self.tag(cur) == Some("pre") {
                        let raw = self.collect_pre_text_in(cur, next_zf);
                        if !raw.strip_suffix('\n').unwrap_or(&raw).is_empty() {
                            found = true;
                            break;
                        }
                        continue;
                    }
                    if self.tag(cur) == Some("code") {
                        if !self.collect_code_text_in(cur, next_zf).is_empty() {
                            found = true;
                            break;
                        }
                        continue;
                    }
                    if self.has_visible_text_in(cur, next_zf) {
                        found = true;
                        break;
                    }
                }
                DomNode::Document { .. } => {
                    if self.has_visible_text_in(cur, zero_font) {
                        found = true;
                        break;
                    }
                }
                DomNode::Ignored => {}
            }
        }
        self.cache.borrow_mut().visible_text[slot] = Some(found);
        found
    }

    fn normalized_plain_text_in(&self, id: NodeId, zero_font: bool) -> String {
        let mut raw = String::new();
        self.collect_plain_text_in(id, zero_font, &mut raw);
        collapse_whitespace(&raw).trim().to_string()
    }

    fn collect_plain_text_in(&self, id: NodeId, zero_font: bool, out: &mut String) {
        for &child in self.children(id) {
            match &self.nodes[child] {
                DomNode::Text(t) => {
                    if !zero_font {
                        out.push_str(&strip_filler_chars(t));
                    }
                }
                DomNode::Element { .. } => {
                    if self.is_hidden_in(child, zero_font) {
                        continue;
                    }
                    let child_style = self.style(child);
                    let next_zf = resolve_zero_font(zero_font, child_style);
                    match self.tag(child) {
                        Some("br") => {
                            if !next_zf {
                                out.push(' ');
                            }
                        }
                        Some(
                            "p" | "div" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                            | "blockquote" | "section" | "article" | "header" | "footer" | "main"
                            | "center" | "address",
                        ) => {
                            out.push(' ');
                            self.collect_plain_text_in(child, next_zf, out);
                            out.push(' ');
                        }
                        _ => self.collect_plain_text_in(child, next_zf, out),
                    }
                }
                DomNode::Document { .. } => self.collect_plain_text_in(child, zero_font, out),
                DomNode::Ignored => {}
            }
        }
    }

    fn collect_pre_text_in(&self, id: NodeId, zero_font: bool) -> String {
        let mut out = String::new();
        self.collect_pre_text_inner(id, zero_font, &mut out);
        out
    }

    fn collect_pre_text_inner(&self, id: NodeId, zero_font: bool, out: &mut String) {
        for &child in self.children(id) {
            match &self.nodes[child] {
                DomNode::Text(t) => {
                    if !zero_font {
                        out.push_str(t);
                    }
                }
                DomNode::Element { .. } => {
                    if self.is_hidden_in(child, zero_font) {
                        continue;
                    }
                    let child_style = self.style(child);
                    let next_zf = resolve_zero_font(zero_font, child_style);
                    if self.tag(child) == Some("br") {
                        if !next_zf {
                            out.push('\n');
                        }
                    } else {
                        self.collect_pre_text_inner(child, next_zf, out);
                    }
                }
                DomNode::Document { .. } => self.collect_pre_text_inner(child, zero_font, out),
                DomNode::Ignored => {}
            }
        }
    }

    fn collect_code_text_in(&self, id: NodeId, zero_font: bool) -> String {
        let mut out = String::new();
        self.collect_code_text_inner(id, zero_font, &mut out);
        out
    }

    fn collect_code_text_inner(&self, id: NodeId, zero_font: bool, out: &mut String) {
        for &child in self.children(id) {
            match &self.nodes[child] {
                DomNode::Text(t) => {
                    if zero_font {
                        continue;
                    }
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
                    if self.is_hidden_in(child, zero_font) {
                        continue;
                    }
                    let child_style = self.style(child);
                    let next_zf = resolve_zero_font(zero_font, child_style);
                    if self.tag(child) == Some("br") {
                        if !next_zf {
                            out.push(' ');
                        }
                    } else {
                        self.collect_code_text_inner(child, next_zf, out);
                    }
                }
                DomNode::Document { .. } => self.collect_code_text_inner(child, zero_font, out),
                DomNode::Ignored => {}
            }
        }
    }

    fn has_surviving_hr_descendant_in(&self, id: NodeId, zero_font: bool) -> bool {
        let slot = id * 2 + usize::from(zero_font);
        if let Some(cached) = self.cache.borrow().surviving_hr[slot] {
            return cached;
        }
        let mut found = false;
        for &child in self.children(id) {
            match &self.nodes[child] {
                DomNode::Element { .. } => {
                    if self.is_hidden_in(child, zero_font) {
                        continue;
                    }
                    let child_style = self.style(child);
                    if self.tag(child) == Some("hr")
                        || self.is_css_divider(child, child_style, zero_font)
                    {
                        found = true;
                        break;
                    }
                    let next_zf = resolve_zero_font(zero_font, child_style);
                    if self.has_surviving_hr_descendant_in(child, next_zf) {
                        found = true;
                        break;
                    }
                }
                DomNode::Document { .. } => {
                    if self.has_surviving_hr_descendant_in(child, zero_font) {
                        found = true;
                        break;
                    }
                }
                DomNode::Text(_) | DomNode::Ignored => {}
            }
        }
        self.cache.borrow_mut().surviving_hr[slot] = Some(found);
        found
    }

    fn has_visible_block_descendant_in(&self, id: NodeId, zero_font: bool) -> bool {
        let slot = id * 2 + usize::from(zero_font);
        if let Some(cached) = self.cache.borrow().visible_block[slot] {
            return cached;
        }
        let mut found = false;
        for &child in self.children(id) {
            match &self.nodes[child] {
                DomNode::Element { .. } => {
                    if self.is_hidden_in(child, zero_font) {
                        continue;
                    }
                    let tag = self.tag(child).unwrap_or("");
                    if RenderCtx::is_block_tag(tag) {
                        found = true;
                        break;
                    }
                    let next_zf = resolve_zero_font(zero_font, self.style(child));
                    if tag != "code" && self.has_visible_block_descendant_in(child, next_zf) {
                        found = true;
                        break;
                    }
                }
                DomNode::Document { .. } => {
                    if self.has_visible_block_descendant_in(child, zero_font) {
                        found = true;
                        break;
                    }
                }
                DomNode::Text(_) | DomNode::Ignored => {}
            }
        }
        self.cache.borrow_mut().visible_block[slot] = Some(found);
        found
    }

    fn has_meaningful_content_in(&self, id: NodeId, zero_font: bool) -> bool {
        let slot = id * 2 + usize::from(zero_font);
        if let Some(cached) = self.cache.borrow().meaningful_content[slot] {
            return cached;
        }
        let found = self.slice_has_meaningful_content_in(self.children(id), zero_font);
        self.cache.borrow_mut().meaningful_content[slot] = Some(found);
        found
    }

    fn slice_has_meaningful_content_in(&self, children: &[NodeId], zero_font: bool) -> bool {
        for &child in children {
            match &self.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(t) => {
                    if !zero_font && !normalize_text_trimmed(t).is_empty() {
                        return true;
                    }
                }
                DomNode::Document { .. } => {
                    if self.has_meaningful_content_in(child, zero_font) {
                        return true;
                    }
                }
                DomNode::Element { .. } => {
                    if self.is_hidden_in(child, zero_font) {
                        continue;
                    }
                    let child_style = self.style(child);
                    if self.is_css_divider(child, child_style, zero_font) {
                        return true;
                    }
                    let next_zf = resolve_zero_font(zero_font, child_style);
                    match self.tag(child) {
                        Some("img") => {
                            if self.is_surviving_image(child) {
                                return true;
                            }
                        }
                        Some("hr") => return true,
                        Some("br") => {}
                        _ => {
                            if self.has_meaningful_content_in(child, next_zf) {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        false
    }

    fn visible_table_rows_in(
        &self,
        table: NodeId,
        parent_zero_font: bool,
        parent_marks: Marks,
    ) -> Vec<Vec<TableCell>> {
        let table_style = self.style(table);
        let table_zf = resolve_zero_font(parent_zero_font, table_style);
        let table_marks = apply_css_marks(parent_marks, table_style);
        let mut rows = Vec::new();
        self.collect_table_rows_in(table, table_zf, table_marks, &mut rows);
        rows
    }

    fn collect_table_rows_in(
        &self,
        parent: NodeId,
        cur_zf: bool,
        cur_marks: Marks,
        rows: &mut Vec<Vec<TableCell>>,
    ) {
        for &child in self.children(parent) {
            let Some(tag) = self.tag(child) else {
                continue;
            };
            if self.is_hidden_in(child, cur_zf) {
                continue;
            }
            let child_style = self.style(child);
            let next_zf = resolve_zero_font(cur_zf, child_style);
            let next_marks = apply_css_marks(cur_marks, child_style);
            match tag {
                "thead" | "tbody" | "tfoot" => {
                    self.collect_table_rows_in(child, next_zf, next_marks, rows);
                }
                "tr" => {
                    let cells: Vec<TableCell> = self
                        .children(child)
                        .iter()
                        .copied()
                        .filter(|&c| {
                            matches!(self.tag(c), Some("td" | "th"))
                                && !self.is_hidden_in(c, next_zf)
                        })
                        .map(|c| {
                            let c_style = self.style(c);
                            TableCell {
                                id: c,
                                zero_font: resolve_zero_font(next_zf, c_style),
                                marks: apply_css_marks(next_marks, c_style),
                            }
                        })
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

#[derive(Clone, Copy, Debug)]
struct TableCell {
    id: NodeId,
    zero_font: bool,
    marks: Marks,
}

fn resolve_zero_font(parent_zero_font: bool, style: &InlineStyle) -> bool {
    if style.font_size.value == Some(Some(0.0))
        || (style.font_size.value.flatten().is_some_and(|fs| fs <= 1.0)
            && style
                .line_height
                .value
                .flatten()
                .is_some_and(|lh| lh <= 1.0))
    {
        true
    } else if style.font_size.value.flatten().is_some_and(|fs| fs > 1.0) {
        false
    } else {
        parent_zero_font
    }
}

fn apply_css_marks(mut marks: Marks, style: &InlineStyle) -> Marks {
    if let Some(bold) = style.font_weight.value.flatten() {
        marks.bold = bold;
    }
    if let Some(italic) = style.font_style.value.flatten() {
        marks.italic = italic;
    }
    if let Some(strike) = style.text_decoration_strike.value.flatten() {
        marks.strike = strike;
    }
    marks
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
    font_weight: Cascaded<Option<bool>>,
    font_style: Cascaded<Option<bool>>,
    text_decoration_strike: Cascaded<Option<bool>>,
    overflow_x: Cascaded<String>,
    overflow_y: Cascaded<String>,
    bg_color: Cascaded<Option<String>>,
    padding: [Cascaded<f32>; 4],        // top, right, bottom, left
    borders: [BorderSide; 4],           // top, right, bottom, left
    border_radius: [Cascaded<bool>; 4], // top-left, top-right, bottom-right, bottom-left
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
        self.border_radius.iter().any(|c| c.value == Some(true))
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
                if let Some(len) = parse_css_length(val, LengthKind::Dimension) {
                    style.width.set(len, important);
                }
            }
            "height" => {
                if let Some(len) = parse_css_length(val, LengthKind::Dimension) {
                    style.height.set(len, important);
                }
            }
            "max-width" => {
                if let Some(len) = parse_css_length(val, LengthKind::MaxDimension) {
                    style.max_width.set(len, important);
                }
            }
            "max-height" => {
                if let Some(len) = parse_css_length(val, LengthKind::MaxDimension) {
                    style.max_height.set(len, important);
                }
            }
            "font-size" => {
                if let Some(len) = parse_css_length(val, LengthKind::FontSize) {
                    style.font_size.set(len, important);
                }
            }
            "line-height" => {
                if let Some(len) = parse_css_length(val, LengthKind::LineHeight) {
                    style.line_height.set(len, important);
                }
            }
            "font-weight" => {
                if let Some(weight) = parse_font_weight(val) {
                    style.font_weight.set(weight, important);
                }
            }
            "font-style" => {
                if let Some(italic) = parse_font_style(val) {
                    style.font_style.set(italic, important);
                }
            }
            "text-decoration" => {
                if let Some(strike) = parse_text_decoration_shorthand(val) {
                    style.text_decoration_strike.set(strike, important);
                }
            }
            "text-decoration-line" => {
                if let Some(strike) = parse_text_decoration_line(val) {
                    style.text_decoration_strike.set(strike, important);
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
                        if is_transparent_color(tok) {
                            style.bg_color.set(None, important);
                            break;
                        }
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
            "border-radius" => {
                if let Some(corners) = parse_border_radius_shorthand(val) {
                    for (slot, positive) in style.border_radius.iter_mut().zip(corners) {
                        slot.set(positive, important);
                    }
                }
            }
            "border-top-left-radius" => {
                if let Some(positive) = parse_corner_radius(val) {
                    style.border_radius[0].set(positive, important);
                }
            }
            "border-top-right-radius" => {
                if let Some(positive) = parse_corner_radius(val) {
                    style.border_radius[1].set(positive, important);
                }
            }
            "border-bottom-right-radius" => {
                if let Some(positive) = parse_corner_radius(val) {
                    style.border_radius[2].set(positive, important);
                }
            }
            "border-bottom-left-radius" => {
                if let Some(positive) = parse_corner_radius(val) {
                    style.border_radius[3].set(positive, important);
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

fn expand_four_corners<'a>(toks: &[&'a str]) -> Option<[&'a str; 4]> {
    match toks {
        [a] => Some([*a, *a, *a, *a]),
        [tl_br, tr_bl] => Some([*tl_br, *tr_bl, *tl_br, *tr_bl]),
        [tl, tr_bl, br] => Some([*tl, *tr_bl, *br, *tr_bl]),
        [tl, tr, br, bl] => Some([*tl, *tr, *br, *bl]),
        _ => None,
    }
}

fn parse_border_radius_shorthand(val: &str) -> Option<[bool; 4]> {
    let mut parts = val.split('/');
    let horiz_str = parts.next()?.trim();
    let vert_str = parts.next().map(str::trim);
    if parts.next().is_some() {
        return None;
    }

    let horiz_toks: Vec<&str> = horiz_str.split_whitespace().collect();
    if horiz_toks.is_empty()
        || horiz_toks.len() > 4
        || !horiz_toks.iter().all(|t| is_valid_radius_tok(t))
    {
        return None;
    }
    let horiz = expand_four_corners(&horiz_toks)?;

    let vert = if let Some(vs) = vert_str {
        let vert_toks: Vec<&str> = vs.split_whitespace().collect();
        if vert_toks.is_empty()
            || vert_toks.len() > 4
            || !vert_toks.iter().all(|t| is_valid_radius_tok(t))
        {
            return None;
        }
        Some(expand_four_corners(&vert_toks)?)
    } else {
        None
    };

    let mut out = [false; 4];
    for i in 0..4 {
        let h_px = parse_px(horiz[i]);
        let v_px = vert.and_then(|v| parse_px(v[i]));
        let has_zero = h_px == Some(0.0) || v_px == Some(0.0);
        let has_pos = h_px.is_some_and(|px| px > 0.0) || v_px.is_some_and(|px| px > 0.0);
        out[i] = !has_zero && has_pos;
    }
    Some(out)
}

fn parse_corner_radius(val: &str) -> Option<bool> {
    if val.contains('/') {
        return None;
    }
    let toks: Vec<&str> = val.split_whitespace().collect();
    if toks.is_empty() || toks.len() > 2 || !toks.iter().all(|t| is_valid_radius_tok(t)) {
        return None;
    }
    let has_zero = toks.iter().any(|t| parse_px(t) == Some(0.0));
    let has_pos = toks.iter().any(|t| parse_px(t).is_some_and(|px| px > 0.0));
    Some(!has_zero && has_pos)
}

#[derive(Clone, Copy)]
enum LengthKind {
    Dimension,
    MaxDimension,
    FontSize,
    LineHeight,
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

/// Parses a CSS length value for `kind` into `Some(Some(px))` for resolved px values
/// (and `0` with any valid CSS unit), `Some(None)` for valid inherited/relative/non-px
/// CSS lengths or property-appropriate keywords, or `None` for invalid declarations.
fn parse_css_length(v: &str, kind: LengthKind) -> Option<Option<f32>> {
    if let Some(px) = parse_px(v) {
        return Some(Some(px));
    }
    let lower = v.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if matches!(kind, LengthKind::FontSize) {
        match lower.as_str() {
            "xx-small" => return Some(Some(9.0)),
            "x-small" => return Some(Some(10.0)),
            "small" => return Some(Some(13.0)),
            "medium" | "initial" => return Some(Some(16.0)),
            "large" => return Some(Some(18.0)),
            "x-large" => return Some(Some(24.0)),
            "xx-large" => return Some(Some(32.0)),
            "xxx-large" => return Some(Some(48.0)),
            "smaller" | "larger" | "inherit" | "unset" | "revert" | "revert-layer" => {
                return Some(None);
            }
            _ => {}
        }
    } else {
        if is_css_global_keyword(&lower) {
            return Some(None);
        }
        let valid_kw = match kind {
            LengthKind::Dimension => {
                matches!(
                    lower.as_str(),
                    "auto" | "min-content" | "max-content" | "fit-content"
                )
            }
            LengthKind::MaxDimension => {
                matches!(
                    lower.as_str(),
                    "none" | "min-content" | "max-content" | "fit-content"
                )
            }
            LengthKind::LineHeight => lower == "normal",
            LengthKind::FontSize => unreachable!(),
        };
        if valid_kw {
            return Some(None);
        }
    }
    for unit in [
        "%", "rem", "em", "pt", "vw", "vh", "ch", "ex", "cm", "mm", "in",
    ] {
        if let Some(num) = lower.strip_suffix(unit) {
            if num.is_empty()
                || num.starts_with('-')
                || num.bytes().any(|b| b.is_ascii_whitespace())
            {
                return None;
            }
            let n: f32 = num.parse().ok()?;
            if !n.is_finite() || n < 0.0 {
                return None;
            }
            if n == 0.0 {
                return Some(Some(0.0));
            }
            if matches!(kind, LengthKind::FontSize) {
                let px = match unit {
                    "pt" => Some(n * (4.0 / 3.0)),
                    "rem" => Some(n * 16.0),
                    "in" => Some(n * 96.0),
                    "cm" => Some(n * (96.0 / 2.54)),
                    "mm" => Some(n * (96.0 / 25.4)),
                    _ => None,
                };
                return Some(px);
            }
            return Some(None);
        }
    }
    None
}

fn parse_font_weight(v: &str) -> Option<Option<bool>> {
    let lower = v.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    match lower.as_str() {
        "bold" | "bolder" => Some(Some(true)),
        "normal" | "lighter" | "initial" => Some(Some(false)),
        "inherit" | "unset" | "revert" | "revert-layer" => Some(None),
        _ => {
            if !lower.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                return None;
            }
            let n: f32 = lower.parse().ok()?;
            if !n.is_finite() || !(1.0..=1000.0).contains(&n) {
                return None;
            }
            Some(Some(n >= 600.0))
        }
    }
}

fn is_css_angle(s: &str) -> bool {
    for unit in ["deg", "grad", "rad", "turn"] {
        if let Some(num) = s.strip_suffix(unit)
            && !num.is_empty()
            && !num.bytes().any(|b| b.is_ascii_whitespace())
            && num.parse::<f32>().is_ok_and(f32::is_finite)
        {
            return true;
        }
    }
    false
}

fn parse_font_style(v: &str) -> Option<Option<bool>> {
    let toks: Vec<String> = v.split_whitespace().map(str::to_ascii_lowercase).collect();
    match toks.as_slice() {
        [only] => match only.as_str() {
            "italic" | "oblique" => Some(Some(true)),
            "normal" | "initial" => Some(Some(false)),
            "inherit" | "unset" | "revert" | "revert-layer" => Some(None),
            _ => None,
        },
        [first, angle] if first == "oblique" && is_css_angle(angle) => Some(Some(true)),
        _ => None,
    }
}

fn is_text_decoration_line_kw(s: &str) -> bool {
    matches!(s, "underline" | "overline" | "line-through" | "blink")
}

fn is_text_decoration_style_kw(s: &str) -> bool {
    matches!(s, "solid" | "double" | "dotted" | "dashed" | "wavy")
}

fn is_common_css_color_name(s: &str) -> bool {
    matches!(
        s,
        "currentcolor"
            | "black"
            | "white"
            | "red"
            | "green"
            | "blue"
            | "yellow"
            | "gray"
            | "grey"
            | "silver"
            | "maroon"
            | "olive"
            | "lime"
            | "aqua"
            | "teal"
            | "navy"
            | "fuchsia"
            | "purple"
            | "orange"
            | "pink"
            | "brown"
            | "cyan"
            | "magenta"
            | "gold"
            | "darkgray"
            | "darkgrey"
            | "lightgray"
            | "lightgrey"
    )
}

fn parse_text_decoration_line(v: &str) -> Option<Option<bool>> {
    let toks: Vec<String> = v.split_whitespace().map(str::to_ascii_lowercase).collect();
    if toks.is_empty() {
        return None;
    }
    if let [only] = toks.as_slice() {
        match only.as_str() {
            "inherit" => return Some(None),
            "none" | "initial" | "unset" | "revert" | "revert-layer" => {
                return Some(Some(false));
            }
            _ => {}
        }
    }
    if toks.iter().all(|t| is_text_decoration_line_kw(t)) {
        return Some(Some(toks.iter().any(|t| t == "line-through")));
    }
    None
}

fn parse_text_decoration_shorthand(v: &str) -> Option<Option<bool>> {
    let raw_toks = css_tokens(v);
    if raw_toks.is_empty() {
        return None;
    }
    if let [only] = raw_toks.as_slice() {
        let low = only.to_ascii_lowercase();
        match low.as_str() {
            "inherit" => return Some(None),
            "none" | "initial" | "unset" | "revert" | "revert-layer" => {
                return Some(Some(false));
            }
            _ => {}
        }
    }
    let mut saw_none = false;
    let mut saw_line = false;
    let mut saw_strike = false;
    let mut saw_style = false;
    let mut saw_color = false;
    let mut saw_thickness = false;

    for tok in raw_toks {
        let low = tok.to_ascii_lowercase();
        if low == "none" {
            if saw_none || saw_line {
                return None;
            }
            saw_none = true;
        } else if is_text_decoration_line_kw(&low) {
            if saw_none {
                return None;
            }
            saw_line = true;
            if low == "line-through" {
                saw_strike = true;
            }
        } else if !saw_style && is_text_decoration_style_kw(&low) {
            saw_style = true;
        } else if !saw_thickness
            && (matches!(low.as_str(), "auto" | "from-font")
                || parse_px(tok).is_some()
                || ["%", "rem", "em", "pt", "ch", "ex"].iter().any(|u| {
                    low.strip_suffix(u).is_some_and(|n| {
                        !n.is_empty()
                            && !n.starts_with('-')
                            && n.parse::<f32>().is_ok_and(|x| x.is_finite() && x >= 0.0)
                    })
                }))
        {
            saw_thickness = true;
        } else if !saw_color
            && (parse_hex_color(tok).is_some()
                || is_transparent_color(tok)
                || is_common_css_color_name(&low))
        {
            saw_color = true;
        } else {
            return None;
        }
    }
    Some(Some(saw_strike))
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

enum TinyIconSearch {
    Empty,
    Found(NodeId, Option<String>),
    Disqualified,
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

struct InlineRunEntry<'a> {
    node: NodeId,
    marks: Marks,
    link: Option<(NodeId, &'a str)>,
    zero_font: bool,
}

struct RenderCtx<'a> {
    dom: &'a Dom,
    mode: MailRenderMode,
    in_data_table: bool,
    active_marks: Marks,
    active_link: Option<(NodeId, &'a str)>,
    zero_font: bool,
}

impl<'a> RenderCtx<'a> {
    fn with_state(&self, zero_font: bool, active_marks: Marks) -> Self {
        Self {
            dom: self.dom,
            mode: self.mode,
            in_data_table: self.in_data_table,
            active_marks,
            active_link: self.active_link,
            zero_font,
        }
    }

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

    fn wrap_active_link(&self, items: Vec<InlineItem>) -> Vec<InlineItem> {
        match self.active_link {
            Some((_, url)) if has_visible_inline_content(&items) => vec![InlineItem::Link {
                url: url.to_string(),
                children: items,
            }],
            _ => items,
        }
    }

    fn emit_children_blocks(&self, children: &[NodeId], at_top_level: bool, out: &mut Vec<Block>) {
        let mut inline_run: Vec<InlineRunEntry<'a>> = Vec::new();
        self.emit_children_into(children, at_top_level, &mut inline_run, out);
        self.flush_inline_run(&mut inline_run, at_top_level, out);
    }

    fn emit_children_into(
        &self,
        children: &[NodeId],
        at_top_level: bool,
        inline_run: &mut Vec<InlineRunEntry<'a>>,
        out: &mut Vec<Block>,
    ) {
        let mut idx = 0usize;
        while idx < children.len() {
            let child = children[idx];
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(_) => {
                    if !self.zero_font {
                        inline_run.push(InlineRunEntry {
                            node: child,
                            marks: self.active_marks,
                            link: self.active_link,
                            zero_font: false,
                        });
                    }
                }
                DomNode::Document { children: sub } => {
                    self.emit_children_into(sub, at_top_level, inline_run, out);
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden_in(child, self.zero_font) {
                        idx += 1;
                        continue;
                    }
                    if !self.in_data_table
                        && let Some(first_icon) = self.extract_tiny_icon_item(child)
                    {
                        let mut icons = vec![first_icon];
                        let mut last_match = idx;
                        let mut scan = idx + 1;
                        while scan < children.len() {
                            let next = children[scan];
                            match &self.dom.nodes[next] {
                                DomNode::Ignored => {
                                    scan += 1;
                                }
                                DomNode::Text(t)
                                    if self.zero_font || normalize_text_trimmed(t).is_empty() =>
                                {
                                    scan += 1;
                                }
                                DomNode::Element { .. }
                                    if self.dom.is_hidden_in(next, self.zero_font) =>
                                {
                                    scan += 1;
                                }
                                DomNode::Element { .. } => {
                                    if let Some(icon) = self.extract_tiny_icon_item(next) {
                                        icons.push(icon);
                                        last_match = scan;
                                        scan += 1;
                                    } else {
                                        break;
                                    }
                                }
                                _ => break,
                            }
                        }
                        if icons.len() >= 2 {
                            self.flush_inline_run(inline_run, at_top_level, out);
                            match self.mode {
                                MailRenderMode::Rich => {
                                    for chunk in icons.chunks(24) {
                                        let row = MailIconRow {
                                            icons: chunk.to_vec(),
                                        };
                                        if let Ok(json) = serde_json::to_string(&row) {
                                            let fence = fence_for_body(&json);
                                            out.push(Block::Rendered(format!(
                                                "{fence}{ICON_ROW_LANG}\n{json}\n{fence}"
                                            )));
                                        }
                                    }
                                }
                                MailRenderMode::Reader => {
                                    let parts: Vec<String> = icons
                                        .iter()
                                        .map(|icon| {
                                            let img_md = format!(
                                                "![{}]({})",
                                                escape_md_text(&icon.alt, false),
                                                encode_md_destination(&icon.url, false),
                                            );
                                            match &icon.link {
                                                Some(href) => format!(
                                                    "[{img_md}]({})",
                                                    encode_md_destination(href, false)
                                                ),
                                                None => img_md,
                                            }
                                        })
                                        .collect();
                                    out.push(Block::Rendered(parts.join(" ")));
                                }
                            }
                            idx = last_match + 1;
                            continue;
                        }
                    }

                    let tag = self.dom.tag(child).unwrap_or("");
                    if Self::is_block_tag(tag) {
                        self.flush_inline_run(inline_run, at_top_level, out);
                        self.emit_block_element(child, at_top_level, out);
                    } else {
                        let child_style = self.dom.style(child);
                        let child_zf = resolve_zero_font(self.zero_font, child_style);
                        if tag != "code"
                            && self.dom.has_visible_block_descendant_in(child, child_zf)
                        {
                            self.emit_inline_wrapper_with_blocks(
                                child,
                                at_top_level,
                                inline_run,
                                out,
                            );
                        } else {
                            inline_run.push(InlineRunEntry {
                                node: child,
                                marks: self.active_marks,
                                link: self.active_link,
                                zero_font: self.zero_font,
                            });
                        }
                    }
                }
            }
            idx += 1;
        }
    }

    fn emit_inline_wrapper_with_blocks(
        &self,
        id: NodeId,
        at_top_level: bool,
        inline_run: &mut Vec<InlineRunEntry<'a>>,
        out: &mut Vec<Block>,
    ) {
        let tag = self.dom.tag(id).unwrap_or("");
        if tag == "small" {
            self.flush_inline_run(inline_run, at_top_level, out);
            self.emit_non_table_block(id, "small", at_top_level, out);
            return;
        }

        if tag == "a"
            && self.mode == MailRenderMode::Rich
            && !self.in_data_table
            && self.active_link.is_none()
            && let Some(hero) =
                self.extract_sole_hero_image_from_slice_in(&[id], self.zero_font, None, None)
        {
            self.flush_inline_run(inline_run, at_top_level, out);
            out.push(Block::Rendered(self.render_hero_image(&hero)));
            return;
        }

        let style = self.dom.style(id);
        let eff_zf = resolve_zero_font(self.zero_font, style);
        let tag_marks = match tag {
            "strong" | "b" => Marks {
                bold: true,
                ..self.active_marks
            },
            "em" | "i" => Marks {
                italic: true,
                ..self.active_marks
            },
            "del" | "s" => Marks {
                strike: true,
                ..self.active_marks
            },
            _ => self.active_marks,
        };
        let eff_marks = apply_css_marks(tag_marks, style);
        let mut child_ctx = RenderCtx {
            dom: self.dom,
            mode: self.mode,
            in_data_table: self.in_data_table,
            active_marks: eff_marks,
            active_link: self.active_link,
            zero_font: eff_zf,
        };
        if tag == "a"
            && child_ctx.active_link.is_none()
            && let Some(href) = self.dom.attr(id, "href")
            && is_allowed_link_url(href)
        {
            child_ctx.active_link = Some((id, href.trim()));
        }
        child_ctx.emit_children_into(self.dom.children(id), at_top_level, inline_run, out);
    }

    fn flush_inline_run(
        &self,
        run: &mut Vec<InlineRunEntry<'a>>,
        at_top_level: bool,
        out: &mut Vec<Block>,
    ) {
        if run.is_empty() {
            return;
        }
        let entries = std::mem::take(run);

        let first_zf = entries[0].zero_font;
        if self.mode == MailRenderMode::Rich
            && !self.in_data_table
            && entries
                .iter()
                .all(|e| e.link.is_none() && e.marks.is_plain() && e.zero_font == first_zf)
        {
            let nodes: Vec<NodeId> = entries.iter().map(|e| e.node).collect();
            if let Some((a_id, a_zf)) = self.extract_sole_cta_link_from_slice_in(&nodes, first_zf)
                && self.is_standalone_styled_cta_link(a_id)
            {
                if let Some(rendered) = self.render_button_from_link(a_id, a_zf, None, None) {
                    out.push(Block::Rendered(rendered));
                }
                return;
            }
            if let Some(hero) =
                self.extract_sole_hero_image_from_slice_in(&nodes, first_zf, None, None)
            {
                out.push(Block::Rendered(self.render_hero_image(&hero)));
                return;
            }
            if let Some(small_id) = self.extract_sole_small_from_slice_in(&nodes, first_zf) {
                let small_ctx = self.with_state(first_zf, Marks::default());
                small_ctx.emit_non_table_block(small_id, "small", at_top_level, out);
                return;
            }
        }

        let mut items = Vec::new();
        let mut i = 0;
        while i < entries.len() {
            let link = entries[i].link;
            let mut j = i + 1;
            while j < entries.len() && entries[j].link == link {
                j += 1;
            }
            match link {
                Some((_, url)) => {
                    let mut group_items = Vec::new();
                    for entry in &entries[i..j] {
                        self.collect_inline_node(
                            entry.node,
                            entry.marks,
                            entry.zero_font,
                            true,
                            &mut group_items,
                        );
                    }
                    if has_visible_inline_content(&group_items) {
                        items.push(InlineItem::Link {
                            url: url.to_string(),
                            children: group_items,
                        });
                    }
                }
                None => {
                    for entry in &entries[i..j] {
                        self.collect_inline_node(
                            entry.node,
                            entry.marks,
                            entry.zero_font,
                            false,
                            &mut items,
                        );
                    }
                }
            }
            i = j;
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
        if self.dom.is_hidden_in(id, self.zero_font) {
            return;
        }

        match tag {
            "hr" => out.push(Block::Hr),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = tag.as_bytes()[1].saturating_sub(b'0') as usize;
                let style = self.dom.style(id);
                let eff_zf = resolve_zero_font(self.zero_font, style);
                let mut h_marks = apply_css_marks(self.active_marks, style);
                if !self.active_marks.bold && style.font_weight.value.flatten() == Some(true) {
                    h_marks.bold = false;
                }
                let mut items = Vec::new();
                for &child in self.dom.children(id) {
                    self.collect_inline_node(
                        child,
                        h_marks,
                        eff_zf,
                        self.active_link.is_some(),
                        &mut items,
                    );
                }
                // Flatten line breaks inside headings to spaces.
                flatten_line_breaks(&mut items);
                let items = self.wrap_active_link(items);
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
                let style = self.dom.style(id);
                let eff_zf = resolve_zero_font(self.zero_font, style);
                let eff_marks = apply_css_marks(self.active_marks, style);
                let child_ctx = self.with_state(eff_zf, eff_marks);
                let mut inner_blocks = Vec::new();
                child_ctx.emit_children_blocks(self.dom.children(id), false, &mut inner_blocks);
                let mut inner = join_blocks(inner_blocks, false);
                if !inner.is_empty() {
                    if inner.starts_with("[!") {
                        inner.insert(0, '\\');
                    }
                    out.push(Block::Rendered(prefix_blockquote(&inner)));
                }
            }
            "pre" => {
                let style = self.dom.style(id);
                let eff_zf = resolve_zero_font(self.zero_font, style);
                if let Some(rendered) = self.render_pre(id, eff_zf) {
                    out.push(Block::Rendered(rendered));
                }
            }
            "table" => self.emit_table(id, at_top_level, out),
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "center"
            | "address" | "small" | "td" | "th" => {
                self.emit_non_table_block(id, tag, at_top_level, out);
            }
            _ => {
                let style = self.dom.style(id);
                let eff_zf = resolve_zero_font(self.zero_font, style);
                let eff_marks = apply_css_marks(self.active_marks, style);
                let child_ctx = self.with_state(eff_zf, eff_marks);
                child_ctx.emit_children_blocks(self.dom.children(id), at_top_level, out);
            }
        }
    }

    fn detect_pseudo_heading_level(
        &self,
        id: NodeId,
        tag: &str,
        style: &InlineStyle,
        eff_zero_font: bool,
    ) -> Option<usize> {
        if !matches!(tag, "div" | "p" | "td" | "th") || eff_zero_font {
            return None;
        }
        if self.dom.has_visible_block_descendant_in(id, eff_zero_font)
            || self.dom.subtree_has_surviving_image(id)
        {
            return None;
        }
        if self
            .extract_sole_cta_link_in(id, eff_zero_font)
            .is_some_and(|(a, _)| self.is_standalone_styled_cta_link(a))
        {
            return None;
        }
        let fs = style.font_size.value.flatten()?;
        let bold = style
            .font_weight
            .value
            .flatten()
            .unwrap_or(self.active_marks.bold);
        let level = if fs >= 26.0 || (fs >= 24.0 && bold) {
            1
        } else if fs >= 22.0 || (fs >= 20.0 && bold) {
            2
        } else if fs >= 18.0 && bold {
            3
        } else {
            return None;
        };
        let len = self
            .dom
            .normalized_plain_text_in(id, eff_zero_font)
            .chars()
            .count();
        if !(1..=140).contains(&len) {
            return None;
        }
        Some(level)
    }

    fn emit_non_table_block(
        &self,
        id: NodeId,
        tag: &str,
        at_top_level: bool,
        out: &mut Vec<Block>,
    ) {
        let style = self.dom.style(id);
        let eff_zf = resolve_zero_font(self.zero_font, style);
        let eff_marks = apply_css_marks(self.active_marks, style);

        // CSS horizontal-rule divider (both Rich and Reader modes, not inside data table).
        if !self.in_data_table && self.dom.is_css_divider(id, style, self.zero_font) {
            out.push(Block::Hr);
            return;
        }

        // Priority 1: Standalone CTA button (Rich mode only).
        if self.mode == MailRenderMode::Rich
            && !self.in_data_table
            && self.active_link.is_none()
            && let Some((a_id, a_zf)) = self.extract_sole_cta_link_in(id, eff_zf)
            && self.is_standalone_styled_cta_link(a_id)
        {
            if let Some(rendered) = self.render_button_from_link(a_id, a_zf, None, None) {
                out.push(Block::Rendered(rendered));
            }
            return;
        }

        // Priority 2: Standalone Hero/Banner image (Rich mode only).
        if self.mode == MailRenderMode::Rich
            && !self.in_data_table
            && self.active_link.is_none()
            && let Some(hero) = self.extract_sole_hero_image_from_slice_in(
                self.dom.children(id),
                eff_zf,
                Some(id),
                None,
            )
        {
            out.push(Block::Rendered(self.render_hero_image(&hero)));
            return;
        }

        // Standalone pseudo-heading promotion (both Rich and Reader modes, not inside data table).
        if !self.in_data_table
            && let Some(level) = self.detect_pseudo_heading_level(id, tag, style, eff_zf)
        {
            let heading_marks = Marks {
                bold: false,
                ..eff_marks
            };
            let mut items = Vec::new();
            for &child in self.dom.children(id) {
                self.collect_inline_node(
                    child,
                    heading_marks,
                    eff_zf,
                    self.active_link.is_some(),
                    &mut items,
                );
            }
            flatten_line_breaks(&mut items);
            let items = self.wrap_active_link(items);
            let text = emit_inline_items(items, false);
            if !text.is_empty() {
                out.push(Block::Rendered(format!("{} {text}", "#".repeat(level))));
            }
            return;
        }

        let child_ctx = self.with_state(eff_zf, eff_marks);

        // Priority 3: Card div/section/article (Rich mode only, at_top_level).
        if self.mode == MailRenderMode::Rich
            && at_top_level
            && matches!(tag, "div" | "section" | "article")
            && self.has_card_visual_cue(id, style)
            && self.dom.has_visible_text_in(id, eff_zf)
            && !self.dom.has_surviving_hr_descendant_in(id, eff_zf)
            && !self.has_disqualifying_nested_table_in(id, eff_zf)
        {
            let mut inner_blocks = Vec::new();
            child_ctx.emit_children_blocks(self.dom.children(id), false, &mut inner_blocks);
            let inner = join_blocks(inner_blocks, true);
            if !inner.is_empty() {
                out.push(Block::Rendered(render_surface(CARD_SURFACE, &inner)));
            }
            return;
        }

        // Priority 4: Footnote / fine print (Rich mode only, at_top_level).
        if self.mode == MailRenderMode::Rich
            && at_top_level
            && self.is_footnote_trigger(tag, style)
            && self.is_footnote_eligible_subtree_in(id, eff_zf)
        {
            let mut inner_blocks = Vec::new();
            child_ctx.emit_children_blocks(self.dom.children(id), false, &mut inner_blocks);
            let inner = join_blocks(inner_blocks, true);
            if !inner.is_empty() {
                out.push(Block::Rendered(render_surface(FOOTNOTE_SURFACE, &inner)));
            }
            return;
        }

        // Priority 5: Ordinary block container preserving at_top_level.
        child_ctx.emit_children_blocks(self.dom.children(id), at_top_level, out);
    }

    fn emit_table(&self, table: NodeId, at_top_level: bool, out: &mut Vec<Block>) {
        let rows = self
            .dom
            .visible_table_rows_in(table, self.zero_font, self.active_marks);

        // Priority 1: Empty.
        if rows.is_empty() {
            return;
        }

        // Priority 2: Bulletproof CTA button (Rich mode only, not inside data table).
        if self.mode == MailRenderMode::Rich
            && !self.in_data_table
            && self.active_link.is_none()
            && let Some(rendered) = self.try_bulletproof_cta_table(table, &rows)
        {
            out.push(Block::Rendered(rendered));
            return;
        }

        // Priority 2.5: Brand/Hero image banner (Rich mode only, not inside data table).
        if self.mode == MailRenderMode::Rich
            && !self.in_data_table
            && self.active_link.is_none()
            && rows.len() == 1
            && rows[0].len() == 1
        {
            let td = rows[0][0];
            if let Some(hero) = self.extract_sole_hero_image_from_slice_in(
                self.dom.children(td.id),
                td.zero_font,
                Some(td.id),
                Some(table),
            ) {
                out.push(Block::Rendered(self.render_hero_image(&hero)));
                return;
            }
        }

        // Priority 3: Callout card (Rich mode only, at_top_level).
        if self.mode == MailRenderMode::Rich
            && at_top_level
            && rows.len() == 1
            && rows[0].len() == 1
        {
            let td = rows[0][0];
            if self.table_cell_has_card_cue(table, td.id)
                && self.dom.has_visible_text_in(td.id, td.zero_font)
                && !self.dom.has_surviving_hr_descendant_in(td.id, td.zero_font)
                && !self.has_disqualifying_nested_table_in(td.id, td.zero_font)
            {
                let td_ctx = self.with_state(td.zero_font, td.marks);
                let mut inner_blocks = Vec::new();
                td_ctx.emit_children_blocks(self.dom.children(td.id), false, &mut inner_blocks);
                let inner = join_blocks(inner_blocks, true);
                if !inner.is_empty() {
                    out.push(Block::Rendered(render_surface(CARD_SURFACE, &inner)));
                }
                return;
            }
        }

        // Priority 3.5: Bordered 2-column headerless key-value card table (both modes).
        if let Some(rendered) = self.try_render_kv_card_table(table, &rows, at_top_level) {
            out.push(Block::Rendered(rendered));
            return;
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
                let cell_tag = self.dom.tag(cell.id).unwrap_or("td");
                let cell_ctx = self.with_state(cell.zero_font, cell.marks);
                cell_ctx.emit_non_table_block(cell.id, cell_tag, at_top_level, out);
            }
        }
    }

    fn try_render_kv_card_table(
        &self,
        table: NodeId,
        rows: &[Vec<TableCell>],
        at_top_level: bool,
    ) -> Option<String> {
        if self.in_data_table || rows.len() < 2 {
            return None;
        }
        if rows.iter().any(|row| row.len() != 2) {
            return None;
        }
        if rows
            .iter()
            .flatten()
            .any(|cell| self.dom.tag(cell.id) == Some("th"))
        {
            return None;
        }

        let table_style = self.dom.style(table);
        let has_border_cue = table_style.has_visible_border()
            || rows[1..].iter().flatten().any(|cell| {
                let st = self.dom.style(cell.id);
                st.borders[0].is_visible() || st.borders[2].is_visible()
            });
        if !has_border_cue {
            return None;
        }

        let mut any_non_empty_value = false;
        for row in rows {
            for cell in row {
                if !self.is_data_table_cell_valid(cell) {
                    return None;
                }
                if self.dom.subtree_has_surviving_image(cell.id) {
                    return None;
                }
                if self
                    .dom
                    .normalized_plain_text_in(cell.id, cell.zero_font)
                    .chars()
                    .count()
                    > 120
                {
                    return None;
                }
            }
            let key_len = self
                .dom
                .normalized_plain_text_in(row[0].id, row[0].zero_font)
                .chars()
                .count();
            if !(1..=60).contains(&key_len) {
                return None;
            }
            if !self
                .dom
                .normalized_plain_text_in(row[1].id, row[1].zero_font)
                .is_empty()
            {
                any_non_empty_value = true;
            }
        }
        if !any_non_empty_value {
            return None;
        }

        let mut lines = Vec::with_capacity(rows.len());
        for row in rows {
            let key_cell = row[0];
            let val_cell = row[1];

            let mut key_items = Vec::new();
            let key_marks = Marks {
                bold: true,
                ..key_cell.marks
            };
            for &child in self.dom.children(key_cell.id) {
                self.collect_inline_node(
                    child,
                    key_marks,
                    key_cell.zero_font,
                    self.active_link.is_some(),
                    &mut key_items,
                );
            }
            flatten_line_breaks(&mut key_items);
            let mut key_items = normalize_inline_items(key_items);
            strip_trailing_colon(&mut key_items);
            let key_items = normalize_inline_items(key_items);
            let key_items = self.wrap_active_link(key_items);

            let key_md = if key_items.is_empty() {
                format_marked_text(":", key_marks, None, Some(' '), false)
                    .unwrap_or_else(|| r"\:".to_string())
            } else if let [InlineItem::Text { text, marks }] = key_items.as_slice()
                && marks.bold
                && !marks.strike
            {
                let inner = format!("{}:", escape_md_text(text, false));
                format_marked_text(&inner, *marks, None, Some(' '), false)
                    .unwrap_or_else(|| format!("{}:", emit_inline_items(key_items, false)))
            } else {
                let rendered = emit_inline_items(key_items, false);
                if rendered.is_empty() {
                    String::new()
                } else {
                    format!("{rendered}:")
                }
            };

            let mut val_items = Vec::new();
            for &child in self.dom.children(val_cell.id) {
                self.collect_inline_node(
                    child,
                    val_cell.marks,
                    val_cell.zero_font,
                    self.active_link.is_some(),
                    &mut val_items,
                );
            }
            flatten_line_breaks(&mut val_items);
            let val_items = self.wrap_active_link(val_items);
            let val_md = emit_inline_items(val_items, false);

            if val_md.is_empty() {
                lines.push(key_md);
            } else {
                lines.push(format!("{key_md} {val_md}"));
            }
        }

        let body = lines.join("  \n");
        if self.mode == MailRenderMode::Rich && at_top_level {
            Some(render_surface(CARD_SURFACE, &body))
        } else {
            Some(body)
        }
    }

    fn try_bulletproof_cta_table(&self, table: NodeId, rows: &[Vec<TableCell>]) -> Option<String> {
        if rows.len() != 1 || rows[0].len() != 1 {
            return None;
        }
        let td = rows[0][0];
        let (a_id, a_zf) = self.extract_sole_cta_link_in(td.id, td.zero_font)?;

        let table_style = self.dom.style(table);
        let td_style = self.dom.style(td.id);
        let a_style = self.dom.style(a_id);

        let a_bg = self.dom.non_neutral_bg(a_id, a_style);
        let td_bg = self.dom.non_neutral_bg(td.id, td_style);
        let table_bg = self.dom.non_neutral_bg(table, table_style);

        let has_cue = a_bg.is_some()
            || td_bg.is_some()
            || table_bg.is_some()
            || (table_style.has_visible_border() && table_style.has_border_radius())
            || (td_style.has_visible_border() && td_style.has_border_radius())
            || (a_style.has_visible_border() && a_style.has_border_radius());

        if !has_cue {
            return None;
        }

        self.render_button_from_link(a_id, a_zf, Some(td.id), Some(table))
    }

    fn has_card_visual_cue(&self, id: NodeId, style: &InlineStyle) -> bool {
        self.dom.non_neutral_bg(id, style).is_some()
            || (style.has_visible_border()
                && (style.has_border_radius() || style.has_card_padding()))
    }

    fn table_cell_has_card_cue(&self, table: NodeId, td: NodeId) -> bool {
        let table_style = self.dom.style(table);
        let td_style = self.dom.style(td);
        if self.has_card_visual_cue(table, table_style) || self.has_card_visual_cue(td, td_style) {
            return true;
        }
        // Also allow border on <table> combined with padding/radius on <td> (or vice versa).
        (table_style.has_visible_border() || td_style.has_visible_border())
            && (table_style.has_border_radius()
                || td_style.has_border_radius()
                || table_style.has_card_padding()
                || td_style.has_card_padding())
    }

    fn has_disqualifying_nested_table_in(&self, container: NodeId, zero_font: bool) -> bool {
        for &child in self.dom.children(container) {
            if self.dom.tag(child).is_none() || self.dom.is_hidden_in(child, zero_font) {
                continue;
            }
            if self.dom.tag(child) == Some("table") {
                let rows = self
                    .dom
                    .visible_table_rows_in(child, zero_font, self.active_marks);
                if rows.is_empty() || self.try_bulletproof_cta_table(child, &rows).is_some() {
                    continue;
                }
                return true;
            }
            let child_style = self.dom.style(child);
            let next_zf = resolve_zero_font(zero_font, child_style);
            if self.has_disqualifying_nested_table_in(child, next_zf) {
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

    fn is_footnote_eligible_subtree_in(&self, root: NodeId, zero_font: bool) -> bool {
        let mut stack: Vec<(NodeId, bool)> = self
            .dom
            .children(root)
            .iter()
            .copied()
            .map(|c| (c, zero_font))
            .collect();
        while let Some((cur, cur_zf)) = stack.pop() {
            let Some(tag) = self.dom.tag(cur) else {
                continue;
            };
            if self.dom.is_hidden_in(cur, cur_zf) {
                continue;
            }
            let st = self.dom.style(cur);
            if self.dom.is_css_divider(cur, st, cur_zf) {
                return false;
            }
            match tag {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "li" | "blockquote"
                | "pre" | "hr" => return false,
                "table" => {
                    if !self
                        .dom
                        .visible_table_rows_in(cur, cur_zf, self.active_marks)
                        .is_empty()
                    {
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
                "div" | "section" | "article" if self.has_card_visual_cue(cur, st) => {
                    return false;
                }
                _ => {}
            }
            let next_zf = resolve_zero_font(cur_zf, st);
            for &c in self.dom.children(cur) {
                stack.push((c, next_zf));
            }
        }
        true
    }

    fn is_real_data_table(&self, table: NodeId, rows: &[Vec<TableCell>]) -> bool {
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
            .any(|cell| self.dom.tag(cell.id) == Some("th"));
        if rows.len() < 2 && !any_th {
            return false;
        }

        for row in rows {
            for cell in row {
                if !self.is_data_table_cell_valid(cell) {
                    return false;
                }
            }
        }
        true
    }

    fn is_data_table_cell_valid(&self, cell: &TableCell) -> bool {
        if self
            .dom
            .normalized_plain_text_in(cell.id, cell.zero_font)
            .chars()
            .count()
            > 240
        {
            return false;
        }
        let mut block_p_div_count = 0usize;
        let mut stack: Vec<(NodeId, bool)> = self
            .dom
            .children(cell.id)
            .iter()
            .copied()
            .map(|c| (c, cell.zero_font))
            .collect();
        while let Some((cur, cur_zf)) = stack.pop() {
            let Some(tag) = self.dom.tag(cur) else {
                continue;
            };
            if self.dom.is_hidden_in(cur, cur_zf) {
                continue;
            }
            let st = self.dom.style(cur);
            if self.dom.is_css_divider(cur, st, cur_zf) {
                return false;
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
                        let (w, _) = self.dom.resolve_image_dims(cur, st);
                        if w.is_some_and(|w| w >= 100.0) {
                            return false;
                        }
                    }
                    continue;
                }
                _ => {}
            }
            let next_zf = resolve_zero_font(cur_zf, st);
            for &c in self.dom.children(cur) {
                stack.push((c, next_zf));
            }
        }
        true
    }

    fn render_data_table(&self, rows: &[Vec<TableCell>]) -> Option<String> {
        let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if max_cols < 2 {
            return None;
        }

        let table_ctx = RenderCtx {
            dom: self.dom,
            mode: self.mode,
            in_data_table: true,
            active_marks: self.active_marks,
            active_link: self.active_link,
            zero_font: self.zero_font,
        };

        let mut rendered_rows: Vec<Vec<String>> = Vec::with_capacity(rows.len());
        for row in rows {
            let mut cells = Vec::with_capacity(max_cols);
            for cell in row {
                let mut items = Vec::new();
                for &child in self.dom.children(cell.id) {
                    table_ctx.collect_inline_node(
                        child,
                        cell.marks,
                        cell.zero_font,
                        table_ctx.active_link.is_some(),
                        &mut items,
                    );
                }
                flatten_line_breaks(&mut items);
                let items = table_ctx.wrap_active_link(items);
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

    fn extract_sole_cta_link_in(
        &self,
        container: NodeId,
        zero_font: bool,
    ) -> Option<(NodeId, bool)> {
        self.extract_sole_cta_link_from_slice_in(self.dom.children(container), zero_font)
    }

    fn extract_sole_cta_link_from_slice_in(
        &self,
        children: &[NodeId],
        zero_font: bool,
    ) -> Option<(NodeId, bool)> {
        let mut found: Option<(NodeId, bool)> = None;

        for &child in children {
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(t) => {
                    if !zero_font && !normalize_text_trimmed(t).is_empty() {
                        return None;
                    }
                }
                DomNode::Document { children: sub } => {
                    if let Some(a) = self.extract_sole_cta_link_from_slice_in(sub, zero_font) {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(a);
                    } else if self.slice_has_meaningful_content_in(sub, zero_font) {
                        return None;
                    }
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden_in(child, zero_font) {
                        continue;
                    }
                    let child_style = self.dom.style(child);
                    if self.dom.is_css_divider(child, child_style, zero_font) {
                        return None;
                    }
                    let next_zf = resolve_zero_font(zero_font, child_style);
                    match self.dom.tag(child) {
                        Some("a") => {
                            let href = self.dom.attr(child, "href")?;
                            if !is_allowed_link_url(href) {
                                return None;
                            }
                            if self.dom.has_visible_block_descendant_in(child, next_zf) {
                                return None;
                            }
                            if self.dom.subtree_has_surviving_image(child) {
                                return None;
                            }
                            let label = self.dom.normalized_plain_text_in(child, next_zf);
                            let len = label.chars().count();
                            if !(1..=80).contains(&len) {
                                return None;
                            }
                            if found.is_some() {
                                return None;
                            }
                            found = Some((child, next_zf));
                        }
                        Some(
                            "p" | "div" | "span" | "center" | "font" | "strong" | "b" | "em" | "i"
                            | "u" | "small",
                        ) => {
                            if let Some(a) = self.extract_sole_cta_link_in(child, next_zf) {
                                if found.is_some() {
                                    return None;
                                }
                                found = Some(a);
                            } else if self
                                .slice_has_meaningful_content_in(self.dom.children(child), next_zf)
                            {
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
        if self.dom.non_neutral_bg(a_id, style).is_some() {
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
        a_zero_font: bool,
        td: Option<NodeId>,
        table: Option<NodeId>,
    ) -> Option<String> {
        let href = self.dom.attr(a_id, "href")?.trim().to_string();
        if !is_allowed_link_url(&href) {
            return None;
        }
        let label = self.dom.normalized_plain_text_in(a_id, a_zero_font);
        let len = label.chars().count();
        if !(1..=80).contains(&len) {
            return None;
        }
        let a_style = self.dom.style(a_id);
        let bg = self
            .dom
            .non_neutral_bg(a_id, a_style)
            .or_else(|| td.and_then(|id| self.dom.non_neutral_bg(id, self.dom.style(id))))
            .or_else(|| table.and_then(|id| self.dom.non_neutral_bg(id, self.dom.style(id))));

        let button = MailButton {
            label,
            url: href,
            bg,
        };
        let json = serde_json::to_string(&button).ok()?;
        let fence = fence_for_body(&json);
        Some(format!("{fence}{BUTTON_LANG}\n{json}\n{fence}"))
    }

    fn extract_sole_hero_image_from_slice_in(
        &self,
        children: &[NodeId],
        zero_font: bool,
        container: Option<NodeId>,
        table: Option<NodeId>,
    ) -> Option<MailImage> {
        let (img_id, wrapping_a, inner_bg) =
            self.find_sole_image_in_slice_in(children, zero_font, None)?;
        let style = self.dom.style(img_id);
        let (width, height) = self.dom.resolve_image_dims(img_id, style);
        let max_dim = match (width, height) {
            (Some(w), Some(h)) => Some(w.max(h)),
            (Some(w), None) => Some(w),
            (None, Some(h)) => Some(h),
            (None, None) => None,
        };
        let is_tiny_icon = max_dim.is_some_and(|d| d <= 40.0);
        let rounded = style.has_border_radius();
        let bg = wrapping_a
            .and_then(|id| self.dom.non_neutral_bg(id, self.dom.style(id)))
            .or(inner_bg)
            .or_else(|| container.and_then(|id| self.dom.non_neutral_bg(id, self.dom.style(id))))
            .or_else(|| table.and_then(|id| self.dom.non_neutral_bg(id, self.dom.style(id))));

        if bg.is_none() && (is_tiny_icon || !(rounded || width.is_some() || height.is_some())) {
            return None;
        }

        let url = self.dom.attr(img_id, "src")?.trim().to_string();
        let alt = self
            .dom
            .attr(img_id, "alt")
            .map(normalize_text_trimmed)
            .unwrap_or_default();
        let link = wrapping_a
            .and_then(|id| self.dom.attr(id, "href"))
            .map(str::trim)
            .filter(|u| is_allowed_link_url(u))
            .map(str::to_string);

        Some(MailImage {
            url,
            alt,
            link,
            width: width.map(|w| w.round() as u32),
            height: height.map(|h| h.round() as u32),
            rounded,
            bg,
        })
    }

    fn find_sole_image_in_slice_in(
        &self,
        children: &[NodeId],
        zero_font: bool,
        inherited_a: Option<NodeId>,
    ) -> Option<(NodeId, Option<NodeId>, Option<String>)> {
        let mut found: Option<(NodeId, Option<NodeId>, Option<String>)> = None;

        for &child in children {
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(t) => {
                    if !zero_font && !normalize_text_trimmed(t).is_empty() {
                        return None;
                    }
                }
                DomNode::Document { children: sub } => {
                    if let Some(hit) = self.find_sole_image_in_slice_in(sub, zero_font, inherited_a)
                    {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(hit);
                    } else if self.slice_has_meaningful_content_in(sub, zero_font) {
                        return None;
                    }
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden_in(child, zero_font) {
                        continue;
                    }
                    let child_style = self.dom.style(child);
                    if self.dom.is_css_divider(child, child_style, zero_font) {
                        return None;
                    }
                    let next_zf = resolve_zero_font(zero_font, child_style);
                    match self.dom.tag(child) {
                        Some("img") => {
                            if !self.dom.is_surviving_image(child) {
                                continue;
                            }
                            if found.is_some() {
                                return None;
                            }
                            found = Some((child, inherited_a, None));
                        }
                        Some("a") => {
                            if inherited_a.is_some() {
                                return None;
                            }
                            if let Some((img_id, a_id, inner_bg)) = self
                                .find_sole_image_in_slice_in(
                                    self.dom.children(child),
                                    next_zf,
                                    Some(child),
                                )
                            {
                                if found.is_some() {
                                    return None;
                                }
                                let bg = inner_bg
                                    .or_else(|| self.dom.non_neutral_bg(child, child_style));
                                found = Some((img_id, a_id, bg));
                            } else if self
                                .slice_has_meaningful_content_in(self.dom.children(child), next_zf)
                            {
                                return None;
                            }
                        }
                        Some("p" | "div" | "span" | "center" | "font" | "small") => {
                            if let Some((img_id, a_id, inner_bg)) = self
                                .find_sole_image_in_slice_in(
                                    self.dom.children(child),
                                    next_zf,
                                    inherited_a,
                                )
                            {
                                if found.is_some() {
                                    return None;
                                }
                                let bg = inner_bg
                                    .or_else(|| self.dom.non_neutral_bg(child, child_style));
                                found = Some((img_id, a_id, bg));
                            } else if self
                                .slice_has_meaningful_content_in(self.dom.children(child), next_zf)
                            {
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

    fn extract_tiny_icon_item(&self, id: NodeId) -> Option<MailIcon> {
        let TinyIconSearch::Found(img_id, link) =
            self.find_tiny_icon_node(id, self.zero_font, self.active_link.map(|(_, u)| u), false)
        else {
            return None;
        };
        let style = self.dom.style(img_id);
        let (width, height) = self.dom.resolve_image_dims(img_id, style);
        let max_dim = match (width, height) {
            (Some(w), Some(h)) => Some(w.max(h)),
            (Some(w), None) => Some(w),
            (None, Some(h)) => Some(h),
            (None, None) => None,
        };
        if !max_dim.is_some_and(|d| d <= 48.0) {
            return None;
        }
        let url = self.dom.attr(img_id, "src")?.trim().to_string();
        let alt = self
            .dom
            .attr(img_id, "alt")
            .map(normalize_text_trimmed)
            .unwrap_or_default();
        Some(MailIcon {
            url,
            alt,
            link,
            width: width.map(|w| w.round() as u32),
            height: height.map(|h| h.round() as u32),
            rounded: style.has_border_radius(),
        })
    }

    fn find_tiny_icon_node(
        &self,
        id: NodeId,
        zero_font: bool,
        inherited_link: Option<&str>,
        in_inline_flow: bool,
    ) -> TinyIconSearch {
        match &self.dom.nodes[id] {
            DomNode::Ignored => TinyIconSearch::Empty,
            DomNode::Text(t) => {
                if !zero_font && !normalize_text_trimmed(t).is_empty() {
                    TinyIconSearch::Disqualified
                } else {
                    TinyIconSearch::Empty
                }
            }
            DomNode::Document { children } => {
                self.find_tiny_icon_slice(children, zero_font, inherited_link, in_inline_flow)
            }
            DomNode::Element { .. } => {
                if self.dom.is_hidden_in(id, zero_font) {
                    return TinyIconSearch::Empty;
                }
                let style = self.dom.style(id);
                if self.dom.is_css_divider(id, style, zero_font) {
                    return TinyIconSearch::Disqualified;
                }
                let tag = self.dom.tag(id).unwrap_or("");
                let next_zf = resolve_zero_font(zero_font, style);
                let is_inline_wrapper = matches!(tag, "a" | "span")
                    || matches!(
                        style.display.value.as_deref(),
                        Some("inline" | "inline-block" | "inline-table")
                    );
                let next_inline_flow = in_inline_flow || is_inline_wrapper;

                if !next_inline_flow
                    && matches!(
                        tag,
                        "div"
                            | "p"
                            | "section"
                            | "article"
                            | "header"
                            | "footer"
                            | "main"
                            | "center"
                            | "table"
                            | "td"
                            | "th"
                    )
                    && self.dom.non_neutral_bg(id, style).is_some()
                {
                    return TinyIconSearch::Disqualified;
                }

                match tag {
                    "img" => {
                        if self.dom.is_surviving_image(id) {
                            TinyIconSearch::Found(id, inherited_link.map(str::to_string))
                        } else {
                            TinyIconSearch::Empty
                        }
                    }
                    "a" => {
                        if inherited_link.is_some() {
                            return TinyIconSearch::Disqualified;
                        }
                        let href = self
                            .dom
                            .attr(id, "href")
                            .map(str::trim)
                            .filter(|u| is_allowed_link_url(u));
                        self.find_tiny_icon_slice(
                            self.dom.children(id),
                            next_zf,
                            href,
                            next_inline_flow,
                        )
                    }
                    "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "div" | "p"
                    | "span" | "center" | "font" | "small" | "section" | "article" | "header"
                    | "footer" | "main" => self.find_tiny_icon_slice(
                        self.dom.children(id),
                        next_zf,
                        inherited_link,
                        next_inline_flow,
                    ),
                    "br" => TinyIconSearch::Empty,
                    _ => TinyIconSearch::Disqualified,
                }
            }
        }
    }

    fn find_tiny_icon_slice(
        &self,
        children: &[NodeId],
        zero_font: bool,
        inherited_link: Option<&str>,
        in_inline_flow: bool,
    ) -> TinyIconSearch {
        let mut found: Option<(NodeId, Option<String>)> = None;
        for &child in children {
            match self.find_tiny_icon_node(child, zero_font, inherited_link, in_inline_flow) {
                TinyIconSearch::Empty => {}
                TinyIconSearch::Disqualified => return TinyIconSearch::Disqualified,
                TinyIconSearch::Found(img_id, link) => {
                    if found.is_some() {
                        return TinyIconSearch::Disqualified;
                    }
                    found = Some((img_id, link));
                }
            }
        }
        match found {
            Some((img_id, link)) => TinyIconSearch::Found(img_id, link),
            None => TinyIconSearch::Empty,
        }
    }

    fn extract_sole_small_from_slice_in(
        &self,
        children: &[NodeId],
        zero_font: bool,
    ) -> Option<NodeId> {
        let mut found: Option<NodeId> = None;
        for &child in children {
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(t) => {
                    if !zero_font && !normalize_text_trimmed(t).is_empty() {
                        return None;
                    }
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden_in(child, zero_font) {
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

    fn slice_has_meaningful_content_in(&self, children: &[NodeId], zero_font: bool) -> bool {
        self.dom
            .slice_has_meaningful_content_in(children, zero_font)
    }

    fn render_hero_image(&self, hero: &MailImage) -> String {
        let json = serde_json::to_string(hero).unwrap_or_default();
        let fence = fence_for_body(&json);
        format!("{fence}{IMAGE_LANG}\n{json}\n{fence}")
    }

    fn render_list(&self, list_id: NodeId, ordered: bool) -> Option<String> {
        let list_style = self.dom.style(list_id);
        let list_zf = resolve_zero_font(self.zero_font, list_style);
        let list_marks = apply_css_marks(self.active_marks, list_style);
        let mut rendered_items = Vec::new();
        let mut index = 1usize;

        for &child in self.dom.children(list_id) {
            if self.dom.tag(child) != Some("li") || self.dom.is_hidden_in(child, list_zf) {
                continue;
            }
            let li_style = self.dom.style(child);
            let li_zf = resolve_zero_font(list_zf, li_style);
            let li_marks = apply_css_marks(list_marks, li_style);
            let li_ctx = self.with_state(li_zf, li_marks);
            let (checkbox, skip_input) = li_ctx.detect_list_checkbox(child);
            let mut item_blocks = Vec::new();
            li_ctx.emit_list_item_children(child, skip_input, &mut item_blocks);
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
                DomNode::Text(t) if self.zero_font || normalize_text_trimmed(t).is_empty() => {
                    continue;
                }
                DomNode::Element { .. } if self.dom.is_hidden_in(child, self.zero_font) => {
                    continue;
                }
                DomNode::Element { .. } => {
                    if self.is_checkbox_input(child) {
                        return (Some(self.dom.has_attr(child, "checked")), Some(child));
                    }
                    if self.dom.tag(child) == Some("p") {
                        let p_zf = resolve_zero_font(self.zero_font, self.dom.style(child));
                        for &sub in self.dom.children(child) {
                            match &self.dom.nodes[sub] {
                                DomNode::Text(t)
                                    if p_zf || normalize_text_trimmed(t).is_empty() =>
                                {
                                    continue;
                                }
                                DomNode::Element { .. } if self.dom.is_hidden_in(sub, p_zf) => {
                                    continue;
                                }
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
        let mut inline_run: Vec<InlineRunEntry<'a>> = Vec::new();
        for &child in self.dom.children(li) {
            if Some(child) == skip_input {
                continue;
            }
            match &self.dom.nodes[child] {
                DomNode::Ignored => {}
                DomNode::Text(_) => {
                    if !self.zero_font {
                        inline_run.push(InlineRunEntry {
                            node: child,
                            marks: self.active_marks,
                            link: self.active_link,
                            zero_font: false,
                        });
                    }
                }
                DomNode::Document { children: sub } => {
                    self.emit_children_into(sub, false, &mut inline_run, out);
                }
                DomNode::Element { .. } => {
                    if self.dom.is_hidden_in(child, self.zero_font) {
                        continue;
                    }
                    let tag = self.dom.tag(child).unwrap_or("");
                    if tag == "p" && skip_input.is_some() {
                        // Filter out the consumed checkbox inside the first <p>.
                        self.flush_inline_run(&mut inline_run, false, out);
                        let p_style = self.dom.style(child);
                        let p_ctx = self.with_state(
                            resolve_zero_font(self.zero_font, p_style),
                            apply_css_marks(self.active_marks, p_style),
                        );
                        let filtered: Vec<NodeId> = self
                            .dom
                            .children(child)
                            .iter()
                            .copied()
                            .filter(|&c| Some(c) != skip_input)
                            .collect();
                        p_ctx.emit_children_blocks(&filtered, false, out);
                    } else if Self::is_block_tag(tag) {
                        self.flush_inline_run(&mut inline_run, false, out);
                        self.emit_block_element(child, false, out);
                    } else {
                        let child_style = self.dom.style(child);
                        let child_zf = resolve_zero_font(self.zero_font, child_style);
                        if tag != "code"
                            && self.dom.has_visible_block_descendant_in(child, child_zf)
                        {
                            self.emit_inline_wrapper_with_blocks(
                                child,
                                false,
                                &mut inline_run,
                                out,
                            );
                        } else {
                            inline_run.push(InlineRunEntry {
                                node: child,
                                marks: self.active_marks,
                                link: self.active_link,
                                zero_font: self.zero_font,
                            });
                        }
                    }
                }
            }
        }
        self.flush_inline_run(&mut inline_run, false, out);
    }

    fn render_pre(&self, pre_id: NodeId, eff_zf: bool) -> Option<String> {
        let raw = self.dom.collect_pre_text_in(pre_id, eff_zf);
        let body = raw.strip_suffix('\n').unwrap_or(&raw);
        if body.is_empty() {
            return None;
        }
        let fence = fence_for_body(body);
        let lang = self
            .extract_code_language(pre_id, eff_zf)
            .unwrap_or_default();
        Some(format!("{fence}{lang}\n{body}\n{fence}"))
    }

    fn extract_code_language(&self, pre_id: NodeId, eff_zf: bool) -> Option<String> {
        let code_class = self
            .dom
            .children(pre_id)
            .iter()
            .copied()
            .find(|&c| self.dom.tag(c) == Some("code") && !self.dom.is_hidden_in(c, eff_zf))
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
        zero_font: bool,
        in_link: bool,
        out: &mut Vec<InlineItem>,
    ) {
        match &self.dom.nodes[id] {
            DomNode::Ignored => {}
            DomNode::Text(t) => {
                if !zero_font {
                    let collapsed = collapse_whitespace(t);
                    if !collapsed.is_empty() {
                        out.push(InlineItem::Text {
                            text: collapsed,
                            marks,
                        });
                    }
                }
            }
            DomNode::Document { children } => {
                for &c in children {
                    self.collect_inline_node(c, marks, zero_font, in_link, out);
                }
            }
            DomNode::Element { .. } => {
                if self.dom.is_hidden_in(id, zero_font) {
                    return;
                }
                let style = self.dom.style(id);
                let next_zf = resolve_zero_font(zero_font, style);
                let tag = self.dom.tag(id).unwrap_or("");
                let tag_marks = match tag {
                    "strong" | "b" => Marks {
                        bold: true,
                        ..marks
                    },
                    "em" | "i" => Marks {
                        italic: true,
                        ..marks
                    },
                    "del" | "s" => Marks {
                        strike: true,
                        ..marks
                    },
                    _ => marks,
                };
                let next_marks = apply_css_marks(tag_marks, style);
                match tag {
                    "br" => out.push(InlineItem::LineBreak),
                    "code" => {
                        let raw = self.dom.collect_code_text_in(id, next_zf);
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
                            self.collect_inline_node(
                                c,
                                next_marks,
                                next_zf,
                                true,
                                &mut link_children,
                            );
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
                            self.collect_inline_node(c, next_marks, next_zf, in_link, out);
                        }
                        out.push(InlineItem::LineBreak);
                    }
                    _ => {
                        for &c in self.dom.children(id) {
                            self.collect_inline_node(c, next_marks, next_zf, in_link, out);
                        }
                    }
                }
            }
        }
    }
}

fn strip_trailing_colon(items: &mut Vec<InlineItem>) {
    let pop_last = match items.last_mut() {
        Some(InlineItem::Text { text, .. }) => {
            let trimmed = text.trim_end_matches(' ');
            if let Some(without_colon) = trimmed.strip_suffix(':') {
                let cleaned = without_colon.trim_end_matches(' ');
                if cleaned.is_empty() {
                    true
                } else {
                    *text = cleaned.to_string();
                    false
                }
            } else {
                false
            }
        }
        Some(InlineItem::Code(code)) => {
            let trimmed = code.trim_end_matches(' ');
            if let Some(without_colon) = trimmed.strip_suffix(':') {
                let cleaned = without_colon.trim_end_matches(' ');
                if cleaned.is_empty() {
                    true
                } else {
                    *code = cleaned.to_string();
                    false
                }
            } else {
                false
            }
        }
        Some(InlineItem::Link { children, .. }) => {
            strip_trailing_colon(children);
            !has_visible_inline_content(children)
        }
        _ => false,
    };
    if pop_last {
        items.pop();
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
                collapse_consecutive_breaks(&mut inner);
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

fn collapse_consecutive_breaks(items: &mut Vec<InlineItem>) {
    let mut prev_break = false;
    items.retain(|item| {
        let is_break = matches!(item, InlineItem::LineBreak);
        let keep = !(is_break && prev_break);
        prev_break = is_break;
        keep
    });
}

fn peek_next_boundary(
    items: &[InlineItem],
    effective_marks: &[Marks],
    rendered_links: &[Option<String>],
    idx: usize,
) -> (Option<char>, bool) {
    for j in (idx + 1)..items.len() {
        match &items[j] {
            InlineItem::Text { text, .. } => {
                if let Some(ch) = escape_md_text(text, false).chars().next() {
                    let m = effective_marks[j];
                    let is_star = (m.bold || m.italic) && !m.strike;
                    return (Some(ch), is_star);
                }
            }
            InlineItem::Code(raw) => {
                if !raw.is_empty() {
                    return (Some('`'), false);
                }
            }
            InlineItem::LineBreak => return (Some('\n'), false),
            InlineItem::Link { .. } => {
                if rendered_links[j].is_some() {
                    return (Some('['), false);
                }
            }
            InlineItem::Image { .. } => return (Some('!'), false),
        }
    }
    (None, false)
}

fn next_actual_boundary(
    actual_first: &[Option<char>],
    actual_is_star: &[bool],
    idx: usize,
) -> (Option<char>, bool) {
    for j in (idx + 1)..actual_first.len() {
        if let Some(ch) = actual_first[j] {
            return (Some(ch), actual_is_star[j]);
        }
    }
    (None, false)
}

fn consumer_parse_options() -> markdown::ParseOptions {
    let mut opts = markdown::ParseOptions::gfm();
    opts.constructs.html_flow = false;
    opts.constructs.html_text = false;
    opts.constructs.math_text = false;
    opts.constructs.math_flow = false;
    opts
}

/// Runs GPUI's `markdown` 1.0.0 parser with panic protection (wooorm/markdown-rs#275).
fn parse_mdast(source: &str) -> Option<markdown::mdast::Node> {
    let opts = consumer_parse_options();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        markdown::to_mdast(source, &opts)
    }))
    .ok()?
    .ok()
}

#[derive(Default, PartialEq, Eq)]
struct MdastSummary {
    text: String,
    has_strong: bool,
    has_em: bool,
    has_strike: bool,
    links: usize,
    images: usize,
    codes: usize,
    table_cells: usize,
}

fn collect_mdast(node: &markdown::mdast::Node, out: &mut MdastSummary) {
    use markdown::mdast::Node;

    match node {
        Node::Text(t) => out.text.push_str(&t.value),
        Node::InlineCode(c) => {
            out.codes += 1;
            out.text.push_str(&c.value);
        }
        Node::Code(c) => out.text.push_str(&c.value),
        Node::Break(_) => out.text.push('\n'),
        Node::Image(img) => {
            out.images += 1;
            out.text.push_str(&img.alt);
        }
        Node::Strong(s) => {
            out.has_strong = true;
            for child in &s.children {
                collect_mdast(child, out);
            }
        }
        Node::Emphasis(e) => {
            out.has_em = true;
            for child in &e.children {
                collect_mdast(child, out);
            }
        }
        Node::Delete(d) => {
            out.has_strike = true;
            for child in &d.children {
                collect_mdast(child, out);
            }
        }
        Node::Link(l) => {
            out.links += 1;
            for child in &l.children {
                collect_mdast(child, out);
            }
        }
        Node::TableCell(tc) => {
            out.table_cells += 1;
            for child in &tc.children {
                collect_mdast(child, out);
            }
        }
        other => {
            if let Some(children) = other.children() {
                for child in children {
                    collect_mdast(child, out);
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct InlineSignature {
    text: String,
    links: usize,
    images: usize,
    codes: usize,
    table_cells: usize,
}

fn mdast_inline_signature(rendered: &str, in_table_cell: bool) -> Option<InlineSignature> {
    let wrapped: std::borrow::Cow<'_, str> = if in_table_cell {
        std::borrow::Cow::Owned(format!("| {rendered} |\n| --- |\n"))
    } else {
        std::borrow::Cow::Borrowed(rendered)
    };
    let root = parse_mdast(&wrapped)?;
    let mut summary = MdastSummary::default();
    collect_mdast(&root, &mut summary);
    Some(InlineSignature {
        text: summary.text,
        links: summary.links,
        images: summary.images,
        codes: summary.codes,
        table_cells: summary.table_cells,
    })
}

fn downgrade_mark(m: Marks) -> Marks {
    if m.strike {
        Marks { strike: false, ..m }
    } else {
        Marks::default()
    }
}

fn render_inline_pass(
    items: &[InlineItem],
    effective_marks: &[Marks],
    rendered_links: &[Option<String>],
    known_next: Option<(&[Option<char>], &[bool])>,
    in_table_cell: bool,
) -> (String, Vec<Option<char>>, Vec<bool>) {
    let mut out = String::new();
    let mut actual_first = vec![None; items.len()];
    let mut actual_is_star = vec![false; items.len()];
    let mut at_line_start = true;

    for (idx, item) in items.iter().enumerate() {
        let start_len = out.len();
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
                emit_inline_code(raw, in_table_cell, &mut out);
                at_line_start = false;
            }
            InlineItem::Image { url, alt } => {
                let alt_escaped = escape_md_text(alt, false);
                let dest = encode_md_destination(url, in_table_cell);
                let _ = write!(out, "![{alt_escaped}]({dest})");
                at_line_start = false;
            }
            InlineItem::Link { .. } => {
                if let Some(link_md) = &rendered_links[idx] {
                    out.push_str(link_md);
                    at_line_start = false;
                }
            }
            InlineItem::Text { text, .. } => {
                let marks = effective_marks[idx];
                if marks.is_plain() {
                    out.push_str(&escape_md_text(text, at_line_start));
                    at_line_start = false;
                } else {
                    let prev_char = out.chars().last();
                    let (next_char, next_star) = match known_next {
                        Some((firsts, stars)) => next_actual_boundary(firsts, stars, idx),
                        None => peek_next_boundary(items, effective_marks, rendered_links, idx),
                    };
                    let inner = escape_md_text(text, false);

                    match format_marked_text(&inner, marks, prev_char, next_char, next_star) {
                        Some(wrapped) => out.push_str(&wrapped),
                        None => out.push_str(&escape_md_text(text, at_line_start)),
                    }
                    at_line_start = false;
                }
            }
        }
        let emitted_slice = &out[start_len..];
        let first_ch = emitted_slice.chars().next();
        actual_first[idx] = first_ch;
        actual_is_star[idx] = first_ch == Some('*') && !effective_marks[idx].is_plain();
    }

    (out, actual_first, actual_is_star)
}

fn emit_settled_inline(
    items: &[InlineItem],
    effective_marks: &[Marks],
    rendered_links: &[Option<String>],
    in_table_cell: bool,
) -> String {
    let (mut out, mut firsts, mut stars) =
        render_inline_pass(items, effective_marks, rendered_links, None, in_table_cell);
    for _ in 0..3 {
        let (next_out, next_firsts, next_stars) = render_inline_pass(
            items,
            effective_marks,
            rendered_links,
            Some((&firsts, &stars)),
            in_table_cell,
        );
        if next_out == out {
            return out;
        }
        out = next_out;
        firsts = next_firsts;
        stars = next_stars;
    }
    out
}

fn emit_inline_items(raw: Vec<InlineItem>, in_table_cell: bool) -> String {
    let items = normalize_inline_items(raw);
    let mut out = String::new();
    emit_inline_slice(&items, in_table_cell, &mut out);
    out
}

fn emit_inline_slice(items: &[InlineItem], in_table_cell: bool, out: &mut String) {
    let rendered_links: Vec<Option<String>> = items
        .iter()
        .map(|item| match item {
            InlineItem::Link { url, children } => {
                let mut label = String::new();
                emit_inline_slice(children, in_table_cell, &mut label);
                if label.is_empty() {
                    None
                } else {
                    let dest = encode_md_destination(url, in_table_cell);
                    Some(format!("[{label}]({dest})"))
                }
            }
            _ => None,
        })
        .collect();

    let mut effective_marks: Vec<Marks> = items
        .iter()
        .map(|item| match item {
            InlineItem::Text { marks, .. } => *marks,
            _ => Marks::default(),
        })
        .collect();

    // Fast path: no marked text items at this level -> zero consumer parses needed.
    if effective_marks.iter().all(|m| m.is_plain()) {
        let (rendered, _, _) = render_inline_pass(
            items,
            &effective_marks,
            &rendered_links,
            None,
            in_table_cell,
        );
        out.push_str(&rendered);
        return;
    }

    let plain_marks = vec![Marks::default(); items.len()];
    let (plain_rendered, _, _) =
        render_inline_pass(items, &plain_marks, &rendered_links, None, in_table_cell);
    let Some(expected_sig) = mdast_inline_signature(&plain_rendered, in_table_cell) else {
        out.push_str(&plain_rendered);
        return;
    };

    let mut rendered = emit_settled_inline(items, &effective_marks, &rendered_links, in_table_cell);
    if mdast_inline_signature(&rendered, in_table_cell).as_ref() == Some(&expected_sig) {
        out.push_str(&rendered);
        return;
    }

    // Assembled inline-run validation failed: downgrade offending marked spans
    // until `markdown` 1.0.0 parses the assembled run with the exact same plain
    // text and inline structure as `plain_rendered`.
    while effective_marks.iter().any(|m| !m.is_plain()) {
        // 1. Prefer a single-span downgrade that fixes the entire assembled run.
        let mut fixed_by_single = None;
        for idx in 0..effective_marks.len() {
            if effective_marks[idx].is_plain() {
                continue;
            }
            let prev = effective_marks[idx];
            effective_marks[idx] = downgrade_mark(prev);
            let candidate =
                emit_settled_inline(items, &effective_marks, &rendered_links, in_table_cell);
            if mdast_inline_signature(&candidate, in_table_cell).as_ref() == Some(&expected_sig) {
                fixed_by_single = Some(candidate);
                break;
            }
            effective_marks[idx] = prev;
        }
        if let Some(candidate) = fixed_by_single {
            rendered = candidate;
            break;
        }

        // 2. Multiple spans are broken or colliding: downgrade any span that fails
        //    even in isolation against plain neighbors.
        let mut downgraded_isolated = false;
        for idx in 0..effective_marks.len() {
            if effective_marks[idx].is_plain() {
                continue;
            }
            let mut solo = plain_marks.clone();
            solo[idx] = effective_marks[idx];
            let solo_rendered = emit_settled_inline(items, &solo, &rendered_links, in_table_cell);
            if mdast_inline_signature(&solo_rendered, in_table_cell).as_ref() != Some(&expected_sig)
            {
                effective_marks[idx] = downgrade_mark(effective_marks[idx]);
                downgraded_isolated = true;
            }
        }
        if !downgraded_isolated {
            // 3. Remaining spans succeed alone but collide together; step down
            //    the rightmost remaining marked span to guarantee convergence.
            if let Some(idx) = effective_marks.iter().rposition(|m| !m.is_plain()) {
                effective_marks[idx] = downgrade_mark(effective_marks[idx]);
            }
        }

        rendered = emit_settled_inline(items, &effective_marks, &rendered_links, in_table_cell);
        if mdast_inline_signature(&rendered, in_table_cell).as_ref() == Some(&expected_sig) {
            break;
        }
    }

    if mdast_inline_signature(&rendered, in_table_cell).as_ref() == Some(&expected_sig) {
        out.push_str(&rendered);
    } else {
        out.push_str(&plain_rendered);
    }
}

fn probe_boundary_prefix(prev: Option<char>) -> String {
    match prev {
        None => "x ".to_string(),
        Some(c) if c.is_whitespace() => "x ".to_string(),
        Some(c) if c.is_ascii_punctuation() => "x.".to_string(),
        Some(c) => format!("x{c}"),
    }
}

fn probe_boundary_suffix(next: Option<char>) -> String {
    match next {
        None => " x".to_string(),
        Some(c) if c.is_whitespace() => " x".to_string(),
        Some(c) if c.is_ascii_punctuation() => ".x".to_string(),
        Some(c) => format!("{c}x"),
    }
}

/// Verifies directly with GPUI's `markdown` 1.0.0 consumer parser that
/// `wrapped` parses with the requested formatting tags and yields the exact
/// same plain text as `inner` in the `(prev_char, next_char)` boundary context
/// (matching all 9,369 Unicode punctuation/symbol entries and `attention.rs`
/// strikethrough flanking rules).
fn verify_marked_with_markdown(
    wrapped: &str,
    inner: &str,
    marks: Marks,
    prev_char: Option<char>,
    next_char: Option<char>,
) -> bool {
    let prefix = probe_boundary_prefix(prev_char);
    let suffix = probe_boundary_suffix(next_char);

    let probe = format!("{prefix}{wrapped}{suffix}");
    let Some(probe_root) = parse_mdast(&probe) else {
        return false;
    };
    let mut probe_summary = MdastSummary::default();
    collect_mdast(&probe_root, &mut probe_summary);

    if (marks.bold && !probe_summary.has_strong)
        || (marks.italic && !probe_summary.has_em)
        || (marks.strike && !probe_summary.has_strike)
    {
        return false;
    }

    let plain_probe = format!("{prefix}{inner}{suffix}");
    let Some(plain_root) = parse_mdast(&plain_probe) else {
        return false;
    };
    let mut plain_summary = MdastSummary::default();
    collect_mdast(&plain_root, &mut plain_summary);

    probe_summary.text == plain_summary.text
}

fn format_marked_text(
    inner: &str,
    marks: Marks,
    prev_char: Option<char>,
    next_char: Option<char>,
    next_star: bool,
) -> Option<String> {
    if inner.is_empty() {
        return None;
    }

    // If strike wraps bold/italic, inner emphasis is bordered by '~' (ASCII punct).
    let (emph_prev, emph_next, emph_next_star) = if marks.strike {
        (Some('~'), Some('~'), false)
    } else {
        (prev_char, next_char, next_star)
    };

    let emph_body = match (marks.bold, marks.italic) {
        (true, true) => {
            if emph_prev != Some('*') && emph_next != Some('*') {
                Some(format!("***{inner}***"))
            } else {
                None
            }
        }
        (true, false) => {
            if emph_prev != Some('*') && emph_next != Some('*') {
                Some(format!("**{inner}**"))
            } else {
                None
            }
        }
        (false, true) => {
            if emph_prev == Some('*') || emph_next_star {
                let effective_next = if emph_next_star { Some('*') } else { emph_next };
                if emph_prev != Some('_') && effective_next != Some('_') {
                    Some(format!("_{inner}_"))
                } else {
                    None
                }
            } else {
                Some(format!("*{inner}*"))
            }
        }
        (false, false) => None,
    };

    if marks.strike {
        let verified_emph = emph_body.filter(|body| {
            let inner_marks = Marks {
                strike: false,
                ..marks
            };
            verify_marked_with_markdown(body, inner, inner_marks, Some('~'), Some('~'))
        });
        let candidate = verified_emph.as_deref().unwrap_or(inner);
        let strike_marks = Marks {
            bold: marks.bold && verified_emph.is_some(),
            italic: marks.italic && verified_emph.is_some(),
            strike: true,
        };
        if prev_char != Some('~') && next_char != Some('~') {
            let wrapped = format!("~~{candidate}~~");
            if verify_marked_with_markdown(&wrapped, inner, strike_marks, prev_char, next_char) {
                return Some(wrapped);
            }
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

    let wrapped = emph_body?;
    let effective_next = if !marks.bold && marks.italic && next_star {
        Some('*')
    } else {
        next_char
    };
    verify_marked_with_markdown(&wrapped, inner, marks, prev_char, effective_next)
        .then_some(wrapped)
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

    #[test]
    fn mjml_zero_font_container_preserves_restored_descendants_and_hides_zero_text() {
        // Nested MJML font-size:0px wrappers with restored heading and paragraph children.
        let mjml = concat!(
            r#"<table role="presentation" style="width:100%"><tr>"#,
            r#"<td style="font-size:0px;padding:20px 0;text-align:center;">"#,
            r#"<div class="mj-column-per-100" style="font-size:0px;text-align:left;display:inline-block;width:100%;">"#,
            r#"<table role="presentation" width="100%"><tr><td style="font-size:0px;padding:10px 25px;">"#,
            r#"<div style="font-size:28px;font-weight:bold;line-height:36px;">Sign in to Claude</div>"#,
            r#"</td></tr><tr><td style="font-size:0px;padding:10px 25px;">"#,
            r#"<div style="font-size:18px;line-height:26px;">Click below.</div>"#,
            r#"</td></tr></table></div></td></tr></table>"#,
        );
        for rendered in [
            html::render_mail(mjml, true),
            html::render_reader(mjml, true),
        ] {
            assert_eq!(rendered.markdown, "# Sign in to Claude\n\nClick below\\.");
        }

        // Direct sibling zero-font text dropped while restored span renders.
        let sibling = r#"<div style="font-size:0">HiddenPreheader<span style="font-size:14px">Shown</span></div>"#;
        assert_eq!(html::render_mail(sibling, false).markdown, "Shown");
        assert_eq!(html::render_reader(sibling, false).markdown, "Shown");

        // Relative units and inherited global keywords stay hidden under font-size:0,
        // including when overriding an earlier local size on the same element.
        for val in [
            "1em",
            "100%",
            "1ch",
            "1ex",
            "smaller",
            "larger",
            "inherit",
            "unset",
            "revert",
            "revert-layer",
        ] {
            let html = format!(
                r#"<div style="font-size:0"><span style="font-size:{val}">Hidden</span></div>"#
            );
            assert_eq!(
                html::render_mail(&html, false).markdown,
                "",
                "font-size:{val} under font-size:0 must stay hidden"
            );
            let override_html = format!(
                r#"<div style="font-size:0"><span style="font-size:16px;font-size:{val}">Hidden</span></div>"#
            );
            assert_eq!(
                html::render_mail(&override_html, false).markdown,
                "",
                "font-size:16px;font-size:{val} under font-size:0 must stay hidden"
            );
        }

        // Zero with any valid CSS unit hides text.
        for zero_unit in [
            "0", "0px", "0pt", "0rem", "0em", "0%", "0cm", "0mm", "0in", "0vw", "0vh", "0ch", "0ex",
        ] {
            let html = format!(r#"<div style="font-size:{zero_unit}">Hidden</div>"#);
            assert_eq!(
                html::render_mail(&html, false).markdown,
                "",
                "font-size:{zero_unit} must hide text"
            );
        }

        // Absolute units, absolute keywords, and `initial` restore visibility;
        // bare whitespace directly under font-size:0 is skipped.
        let abs_no_inner_space = concat!(
            r#"<div style="font-size:0">"#,
            r#"<span style="font-size:12pt">Pt</span> "#,
            r#"<span style="font-size:1rem">Rem</span> "#,
            r#"<span style="font-size:medium">Med</span> "#,
            r#"<span style="font-size:initial">Init</span>"#,
            r#"</div>"#,
        );
        assert_eq!(
            html::render_mail(abs_no_inner_space, false).markdown,
            "PtRemMedInit"
        );

        let abs_with_inner_space = concat!(
            r#"<div style="font-size:0">"#,
            r#"<span style="font-size:12pt">Pt </span>"#,
            r#"<span style="font-size:1rem">Rem </span>"#,
            r#"<span style="font-size:medium">Med</span>"#,
            r#"</div>"#,
        );
        assert_eq!(
            html::render_mail(abs_with_inner_space, false).markdown,
            "Pt Rem Med"
        );

        for abs_val in [
            "0.2in",
            "0.5cm",
            "5mm",
            "xx-small",
            "x-small",
            "small",
            "large",
            "x-large",
            "xx-large",
            "xxx-large",
        ] {
            let html = format!(
                r#"<div style="font-size:0"><span style="font-size:{abs_val}">Ok</span></div>"#
            );
            assert_eq!(
                html::render_mail(&html, false).markdown,
                "Ok",
                "font-size:{abs_val} must restore visibility"
            );
        }

        // Zero-font + surviving image + sibling hidden text keeps posto-image and drops Ghost.
        let img_ghost = r#"<div style="font-size:0">Ghost<img src="https://x.example/hero.png" width="650" alt="Hero"></div>"#;
        let rendered_img = html::render_mail(img_ghost, true).markdown;
        assert!(rendered_img.contains("```posto-image\n"), "{rendered_img}");
        assert!(
            rendered_img.contains("https://x.example/hero.png"),
            "{rendered_img}"
        );
        assert!(!rendered_img.contains("Ghost"), "{rendered_img}");

        // Duplicate declarations with !important and empty/invalid declarations.
        assert_eq!(
            html::render_mail(
                r#"<div style="font-size:0px !important;font-size:16px">Hidden</div>"#,
                false
            )
            .markdown,
            ""
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="font-size:16px;font-size:">Shown</div>"#,
                false
            )
            .markdown,
            "Shown"
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="font-size:16px;font-size:-5px;font-size:garbage">Shown</div>"#,
                false
            )
            .markdown,
            "Shown"
        );
        // Verify Dom::is_hidden delegates to is_hidden_in(id, false).
        let dom = parse_dom(r#"<div style="font-size:0">Gone</div>"#);
        let body = dom.find_body().expect("body");
        let div = dom.children(body)[0];
        assert!(dom.is_hidden(div));
    }

    #[test]
    fn mjml_css_divider_and_pseudo_headings_and_inline_css_marks() {
        // MJML CSS horizontal-rule divider.
        let divider_html = concat!(
            "<p>Above</p>",
            r#"<p style="border-top:solid 1px #DDDDDD;font-size:1px;margin:0 auto;width:100%"></p>"#,
            "<p>Below</p>",
        );
        assert_eq!(
            html::render_mail(divider_html, false).markdown,
            "Above\n\n---\n\nBelow"
        );
        assert_eq!(
            html::render_reader(divider_html, false).markdown,
            "Above\n\n---\n\nBelow"
        );

        // 4-sided empty box must NOT emit ---.
        let four_sided = r#"<p>Above</p><div style="border:1px solid #ddd"></div><p>Below</p>"#;
        assert_eq!(
            html::render_mail(four_sided, false).markdown,
            "Above\n\nBelow"
        );
        assert_eq!(
            html::render_mail(r#"<div style="border:1px solid #ddd"></div>"#, false).markdown,
            ""
        );

        // Image + CSS divider inside font-size:0 preserves BOTH image and --- while dropping Ghost.
        let img_and_div = concat!(
            "<p>Before</p>",
            r#"<div style="font-size:0">"#,
            r#"<img src="https://x.example/b.png" width="650" alt="Promo">"#,
            r#"<p style="border-top:1px solid #ddd;font-size:0">Ghost</p>"#,
            "</div>",
            "<p>After</p>",
        );
        let rich_img_div = html::render_mail(img_and_div, true).markdown;
        assert!(
            rich_img_div.contains("```posto-image\n"),
            "missing posto-image: {rich_img_div}"
        );
        assert!(
            rich_img_div.contains("\n\n---\n\nAfter"),
            "missing divider: {rich_img_div}"
        );
        assert!(
            !rich_img_div.contains("Ghost"),
            "zero-font Ghost leaked: {rich_img_div}"
        );
        let reader_img_div = html::render_reader(img_and_div, true).markdown;
        assert_eq!(
            reader_img_div,
            "Before\n\n![Promo](<https://x.example/b.png>)\n\n---\n\nAfter"
        );

        // CTA link + CSS divider inside one wrapper preserves BOTH CTA and ---.
        let cta_and_div = concat!(
            "<p>Before</p>",
            "<div>",
            r#"<a href="https://x.example/act" style="background:#16745e">Act</a>"#,
            r#"<p style="border-top:1px solid #ddd"></p>"#,
            "</div>",
            "<p>After</p>",
        );
        let rich_cta_div = html::render_mail(cta_and_div, true).markdown;
        assert!(
            rich_cta_div.contains("```posto-button\n"),
            "missing posto-button: {rich_cta_div}"
        );
        assert!(
            rich_cta_div.contains("\n\n---\n\nAfter"),
            "CTA swallowed divider: {rich_cta_div}"
        );

        // Standalone pseudo-headings.
        for (src, expected) in [
            (
                r#"<div style="font-size:28px;font-weight:bold">Title</div>"#,
                "# Title",
            ),
            (
                r#"<div style="font-size:20px;font-weight:bold">Sub</div>"#,
                "## Sub",
            ),
            (
                r#"<div style="font-size:18px;font-weight:bold">Small</div>"#,
                "### Small",
            ),
            (
                r#"<div style="font-size:28px;font-weight:bold">   </div>"#,
                "",
            ),
        ] {
            assert_eq!(html::render_mail(src, false).markdown, expected, "{src}");
            assert_eq!(html::render_reader(src, false).markdown, expected, "{src}");
        }
        // > 140 chars stays an ordinary paragraph (not promoted to heading).
        let long_text = "A".repeat(141);
        let long_heading =
            format!(r#"<div style="font-size:28px;font-weight:bold">{long_text}</div>"#);
        let long_md = html::render_mail(&long_heading, false).markdown;
        assert!(
            !long_md.starts_with("# "),
            "overlong text promoted: {long_md}"
        );
        assert_eq!(long_md, format!("**{long_text}**"));

        // Inline CSS typography marks & CSS inheritance rules.
        assert_eq!(
            html::render_mail(r#"<span style="font-weight:700">Bold</span>"#, false).markdown,
            "**Bold**"
        );
        assert_eq!(
            html::render_mail(
                r#"<span style="font-weight:bold">A <span style="font-weight:normal">B</span></span>"#,
                false
            )
            .markdown,
            "**A** B"
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="font-weight:bold;font-style:italic"><span style="font-weight:inherit;font-style:unset">Text</span></div>"#,
                false
            )
            .markdown,
            "***Text***"
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="font-weight:bold"><span style="font-weight:normal;font-weight:inherit">Text</span></div>"#,
                false
            )
            .markdown,
            "**Text**"
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="text-decoration:line-through"><span style="text-decoration:unset">Plain</span> <span style="text-decoration:inherit">Kept</span></div>"#,
                false
            )
            .markdown,
            "Plain ~~Kept~~"
        );
        assert_eq!(
            html::render_mail(
                r#"<span style="font-style:oblique 14deg">Slanted</span>"#,
                false
            )
            .markdown,
            "*Slanted*"
        );

        // Table, row-group (tbody), and row (tr) ancestry inheritance in both Rich and Reader.
        for table_html in [
            r#"<table role="presentation" style="font-weight:bold;font-style:italic"><tr><td>A</td><td style="font-weight:normal">B</td></tr></table>"#,
            r#"<table role="presentation"><tbody style="font-weight:bold;font-style:italic"><tr><td>A</td><td style="font-weight:normal">B</td></tr></tbody></table>"#,
            r#"<table role="presentation"><tbody><tr style="font-weight:bold;font-style:italic"><td>A</td><td style="font-weight:normal">B</td></tr></tbody></table>"#,
        ] {
            assert_eq!(
                html::render_mail(table_html, false).markdown,
                "***A***\n\n*B*",
                "rich: {table_html}"
            );
            assert_eq!(
                html::render_reader(table_html, false).markdown,
                "***A***\n\n*B*",
                "reader: {table_html}"
            );
        }

        let tbody_zero = r#"<table role="presentation"><tbody style="font-size:0"><tr><td style="font-size:16px">Shown</td><td>Ghost</td></tr></tbody></table>"#;
        assert_eq!(html::render_mail(tbody_zero, false).markdown, "Shown");
        assert_eq!(html::render_reader(tbody_zero, false).markdown, "Shown");
    }

    #[test]
    fn bordered_kv_presentation_table_renders_as_card_and_flat_reader() {
        let kv_html = concat!(
            r#"<table role="presentation" style="border:1px solid #e5e4df;border-radius:12px">"#,
            "<tr><td>Computer</td><td>joshua-desktop</td></tr>",
            "<tr><td>Location:</td><td>Lebanon, TN</td></tr>",
            "</table>",
        );
        let rich = html::render_mail(kv_html, false).markdown;
        assert!(rich.starts_with("> [!card]\n>\n"), "{rich}");
        assert!(rich.contains("> **Computer:** joshua-desktop"), "{rich}");
        assert!(rich.contains("> **Location:** Lebanon, TN"), "{rich}");
        assert!(!rich.contains("::"), "must not double colon: {rich}");
        assert!(!rich.contains("| --- |"), "must not emit GFM table: {rich}");

        let reader = html::render_reader(kv_html, false).markdown;
        assert!(!reader.contains("[!card]"), "{reader}");
        assert_eq!(
            reader,
            "**Computer:** joshua-desktop  \n**Location:** Lebanon, TN"
        );

        // Row-divider-only cue (border-top on rows[1..]) also qualifies.
        let row_divider_kv = concat!(
            r#"<table role="presentation">"#,
            "<tr><td>Computer</td><td>joshua-desktop</td></tr>",
            r#"<tr><td style="border-top:1px solid #eee">When</td><td style="border-top:1px solid #eee">Today</td></tr>"#,
            "</table>",
        );
        let rd_rich = html::render_mail(row_divider_kv, false).markdown;
        assert!(rd_rich.starts_with("> [!card]\n>\n"), "{rd_rich}");
        assert!(rd_rich.contains("> **When:** Today"), "{rd_rich}");

        // Background-only presentation table does NOT trigger KV card.
        let bg_only = r##"<table role="presentation" bgcolor="#eef3f7"><tr><td>A</td><td>B</td></tr><tr><td>C</td><td>D</td></tr></table>"##;
        assert_eq!(
            html::render_mail(bg_only, false).markdown,
            "A\n\nB\n\nC\n\nD"
        );

        // 1-row bordered 2-col presentation table does NOT trigger KV card.
        let one_row = r#"<table role="presentation" style="border:1px solid #ddd"><tr><td>A</td><td>B</td></tr></table>"#;
        assert_eq!(html::render_mail(one_row, false).markdown, "A\n\nB");

        // 3-col bordered presentation table does NOT trigger KV card.
        let three_col = r#"<table role="presentation" style="border:1px solid #ddd"><tr><td>A</td><td>B</td><td>C</td></tr><tr><td>1</td><td>2</td><td>3</td></tr></table>"#;
        assert_eq!(
            html::render_mail(three_col, false).markdown,
            "A\n\nB\n\nC\n\n1\n\n2\n\n3"
        );

        // Unbordered presentation table does NOT trigger KV card.
        let unbordered = r#"<table role="presentation"><tr><td>A</td><td>B</td></tr><tr><td>1</td><td>2</td></tr></table>"#;
        assert_eq!(
            html::render_mail(unbordered, false).markdown,
            "A\n\nB\n\n1\n\n2"
        );
    }

    #[test]
    fn anthropic_mjml_email_renders_heading_body_card_cta_divider_footer() {
        let anthropic_mjml = concat!(
            r#"<div style="display:none;max-height:0;overflow:hidden;">Sign in link for Claude</div>"#,
            r#"<table role="presentation" width="100%"><tr><td style="font-size:0px;padding:24px 0;">"#,
            r#"<div class="mj-column-per-100" style="font-size:0px;display:inline-block;width:100%;">"#,
            r#"<table role="presentation" width="100%">"#,
            r#"<tr><td style="font-size:0px;padding:10px 25px;">"#,
            r#"<img src="https://claude.ai/images/claude-logo.png" width="112" height="33" alt="Claude">"#,
            r#"</td></tr>"#,
            r#"<tr><td style="font-size:0px;padding:10px 25px;">"#,
            r#"<div style="font-size:28px;font-weight:bold;line-height:36px;">Sign in to Claude</div>"#,
            r#"</td></tr>"#,
            r#"<tr><td style="font-size:0px;padding:10px 25px;">"#,
            r#"<div style="font-size:16px;line-height:24px;">We received a sign-in request from a new device.</div>"#,
            r#"</td></tr>"#,
            r#"<tr><td style="font-size:0px;padding:10px 25px;">"#,
            r#"<table role="presentation" style="border:1px solid #e5e4df;border-radius:12px;width:100%">"#,
            r#"<tr><td style="font-size:14px;padding:8px">Computer</td><td style="font-size:14px;padding:8px">joshua-desktop</td></tr>"#,
            r#"<tr><td style="font-size:14px;padding:8px;border-top:1px solid #e5e4df">Location</td><td style="font-size:14px;padding:8px;border-top:1px solid #e5e4df">Lebanon, TN</td></tr>"#,
            r#"<tr><td style="font-size:14px;padding:8px;border-top:1px solid #e5e4df">IP address</td><td style="font-size:14px;padding:8px;border-top:1px solid #e5e4df">198.51.100.42</td></tr>"#,
            r#"<tr><td style="font-size:14px;padding:8px;border-top:1px solid #e5e4df">When</td><td style="font-size:14px;padding:8px;border-top:1px solid #e5e4df">Dec 9, 2026</td></tr>"#,
            r#"</table>"#,
            r#"</td></tr>"#,
            r#"<tr><td style="font-size:0px;padding:16px 25px;">"#,
            r##"<table role="presentation"><tr><td bgcolor="#141413" style="background:#141413;border-radius:8px;padding:12px 24px"><a href="https://claude.ai/magic-link?t=abc" style="display:inline-block;background:#141413;color:#ffffff;font-size:16px;font-weight:500;">Sign in to Claude</a></td></tr></table>"##,
            r#"</td></tr>"#,
            r#"<tr><td style="font-size:0px;padding:10px 25px;">"#,
            r#"<p style="border-top:solid 1px #DDDDDD;font-size:1px;margin:0px auto;width:100%"></p>"#,
            r#"</td></tr>"#,
            r#"<tr><td style="font-size:0px;padding:10px 25px;">"#,
            r#"<div style="font-size:12px;line-height:18px;">Anthropic PBC · <a href="https://claude.ai/help">Help Center</a> · <a href="https://claude.ai/privacy">Privacy</a></div>"#,
            r#"</td></tr>"#,
            r#"</table></div></td></tr></table>"#,
        );

        let (rich, rich_cleans) =
            html::count_cleans_on_thread(|| html::render_mail(anthropic_mjml, true));
        assert_eq!(rich_cleans, 1, "render_mail must do 1 ammonia clean pass");
        assert!(!rich.markdown.contains("Sign in link for Claude"));

        let h_pos = rich
            .markdown
            .find("\n\n# Sign in to Claude\n\n")
            .expect("missing H1 heading");
        let b_pos = rich
            .markdown
            .find("We received a sign-in request from a new device\\.")
            .expect("missing body");
        let c_pos = rich.markdown.find("> [!card]\n>\n").expect("missing card");
        let cta_pos = rich
            .markdown
            .find("```posto-button\n")
            .expect("missing CTA button");
        let hr_pos = rich.markdown.find("\n\n---\n\n").expect("missing divider");
        let f_pos = rich
            .markdown
            .find("[Help Center](<https://claude.ai/help>)")
            .expect("missing footer link");

        assert!(
            h_pos < b_pos && b_pos < c_pos && c_pos < cta_pos && cta_pos < hr_pos && hr_pos < f_pos,
            "sections out of order:\n{}",
            rich.markdown
        );
        assert!(rich.markdown.contains("> **Computer:** joshua-desktop"));
        assert!(rich.markdown.contains("> **Location:** Lebanon, TN"));
        assert!(
            rich.markdown
                .contains("> **IP address:** 198\\.51\\.100\\.42")
        );
        assert!(rich.markdown.contains("> **When:** Dec 9, 2026"));
        assert!(rich.markdown.contains(r##""bg":"#141413""##));
        assert!(
            rich.markdown
                .contains("[Privacy](<https://claude.ai/privacy>)")
        );

        let (reader, reader_cleans) =
            html::count_cleans_on_thread(|| html::render_reader(anthropic_mjml, true));
        assert_eq!(
            reader_cleans, 1,
            "render_reader must do 1 ammonia clean pass"
        );
        assert!(!reader.markdown.contains("[!card]"));
        assert!(!reader.markdown.contains("posto-button"));
        let rh = reader
            .markdown
            .find("\n\n# Sign in to Claude\n\n")
            .expect("reader H1 heading");
        let rb = reader
            .markdown
            .find("We received a sign-in request from a new device\\.")
            .expect("reader body");
        let rc = reader
            .markdown
            .find("**Computer:** joshua-desktop")
            .expect("reader kv");
        let rcta = reader
            .markdown
            .find("[Sign in to Claude](<https://claude.ai/magic-link?t=abc>)")
            .expect("reader cta link");
        let rhr = reader.markdown.find("\n\n---\n\n").expect("reader divider");
        let rf = reader
            .markdown
            .find("[Help Center](<https://claude.ai/help>)")
            .expect("reader footer");
        assert!(
            rh < rb && rb < rc && rc < rcta && rcta < rhr && rhr < rf,
            "reader sections out of order:\n{}",
            reader.markdown
        );
    }

    #[test]
    fn markdown_1_inline_validation_and_plain_text_fence() {
        // 1. plain_text_code_fence edge cases.
        assert_eq!(plain_text_code_fence(""), "");
        assert_eq!(plain_text_code_fence("\n"), "");
        assert_eq!(plain_text_code_fence("   "), "```\n   \n```");
        assert_eq!(plain_text_code_fence("line\n"), "```\nline\n```");
        assert_eq!(plain_text_code_fence("line\n\n"), "```\nline\n\n```");
        assert_eq!(plain_text_code_fence("a\n```\nb"), "````\na\n```\nb\n````");

        // 2. markdown 1.0 strikethrough/emphasis flanking and adjacent-span fallback.
        for (source, expected_md) in [
            ("<p>a<del><strong>a</strong></del></p>", "a**a**"),
            ("<p>a<del><em>a</em></del></p>", "a*a*"),
            ("<p>a<del><strong><em>a</em></strong></del></p>", "a***a***"),
            ("<p><del><strong>a</strong></del>b</p>", "**a**b"),
            ("<p>a<del>!</del>b</p>", r"a\!b"),
            ("<p><del><strong>a</strong></del></p>", "~~**a**~~"),
            ("<p>a<del>b</del>c</p>", "a~~b~~c"),
        ] {
            for rendered in [
                html::render_mail(source, true),
                html::render_reader(source, true),
            ] {
                assert_eq!(rendered.markdown, expected_md, "source={source:?}");
            }
        }

        // Unicode symbols recognized as punctuation by markdown 1.0 + adjacent span fallback.
        for (source, expected_text) in [
            ("<p>a<del>&#x2427;</del>b</p>", "a\u{2427}b"),
            ("<p>a<strong>&#x1B4E;</strong>b</p>", "a\u{1B4E}b"),
            ("<p>a<em>&#x1FABE;</em>b</p>", "a\u{1FABE}b"),
            ("<p><del><em>a</em></del><strong>a!</strong>a</p>", "aa!a"),
            ("<p><del><em>a</em></del><strong>!a</strong>b</p>", "a!ab"),
        ] {
            let md = html::render_mail(source, true).markdown;
            let sig = mdast_inline_signature(&md, false)
                .expect("markdown 1.0 must parse generated output");
            assert_eq!(sig.text, expected_text, "source={source:?}, md={md:?}");
        }

        // 3. Inline wrapper containing block descendant preserves active link and marks.
        let anchor_block =
            r#"<div>Hello <a href="https://x">world<h2>Heading</h2>end</a> tail</div>"#;
        assert_eq!(
            html::render_mail(anchor_block, true).markdown,
            "Hello [world](<https://x>)\n\n## [Heading](<https://x>)\n\n[end](<https://x>) tail"
        );
        let strong_blocks = "<strong><p>Bold one</p><p>Bold two</p></strong>";
        assert_eq!(
            html::render_mail(strong_blocks, true).markdown,
            "**Bold one**\n\n**Bold two**"
        );
        let double_br_link = r#"<a href="https://x">A<br><br>B</a>"#;
        let md_br = html::render_mail(double_br_link, true).markdown;
        let sig_br = mdast_inline_signature(&md_br, false).expect("parse link");
        assert_eq!(sig_br.links, 1, "{md_br:?}");

        // 4. 4-corner border-radius shorthand and per-corner cascade with !important.
        assert!(
            parse_inline_style("border-radius:0;border-bottom-right-radius:8px")
                .has_border_radius()
        );
        assert!(
            parse_inline_style("border-top-left-radius:8px !important;border-radius:0")
                .has_border_radius()
        );
        assert!(
            !parse_inline_style("border-radius:8px 0 0 0;border-top-left-radius:0")
                .has_border_radius()
        );
        assert!(
            parse_inline_style("border-radius:8px 0 0 0;border-top-right-radius:0")
                .has_border_radius()
        );
        assert!(!parse_inline_style("border-radius:8px / 0").has_border_radius());

        // 5. transparent / rgba(..., 0) / #rrggbb00 background reset vs invalid color.
        assert_eq!(
            parse_inline_style("background:#16745e;background:rgba(22,116,94,0)")
                .bg_color
                .value,
            Some(None)
        );
        assert_eq!(
            parse_inline_style("background-color:#16745e;background-color:#16745e00")
                .bg_color
                .value,
            Some(None)
        );
        assert_eq!(
            parse_inline_style("background:#16745e;background:bogus")
                .bg_color
                .value,
            Some(Some("#16745e".to_string()))
        );

        // 6. Property-specific length keyword cascade.
        assert_eq!(
            html::render_mail(
                r#"<div style="font-size:0;font-size:auto">Secret</div><p>Body</p>"#,
                false
            )
            .markdown,
            "Body"
        );
        assert_eq!(
            html::render_mail(
                r#"<div style="height:0;height:auto;overflow:hidden">Shown</div>"#,
                false
            )
            .markdown,
            "Shown"
        );
    }

    #[test]
    fn nested_zero_font_bordered_wrappers_linear_time_depth_30() {
        for (inner, expected) in [
            ("<hr>", "Before\n\n---\n\nAfter"),
            (
                r#"<span style="font-size:16px">Shown</span>"#,
                "Before\n\nShown\n\nAfter",
            ),
        ] {
            // Verify linear evaluation bound at modest depth first (so any cache bypass
            // fails immediately on the bound rather than timing out), then at depth 30.
            for depth in [8usize, 30usize] {
                let source = format!(
                    "<p>Before</p>{}{inner}{}<p>After</p>",
                    r#"<div style="font-size:0;border-top:1px solid #ddd">"#.repeat(depth),
                    "</div>".repeat(depth),
                );
                let dom = parse_dom(&source);
                let root = dom.find_body().unwrap_or(0);
                let _ = dom.is_hidden_in(root, false);
                for &child in dom.children(root) {
                    let _ = dom.is_hidden_in(child, false);
                }
                let evals = dom.cache.borrow().evals;
                assert!(
                    evals <= dom.nodes.len() * 6,
                    "non-linear DOM query work at depth={depth}: evals={evals}, nodes={}",
                    dom.nodes.len()
                );

                let started = std::time::Instant::now();
                let rich = html::render_mail(&source, true);
                let reader = html::render_reader(&source, true);
                let elapsed = started.elapsed();
                assert_eq!(rich.markdown, expected, "rich depth={depth}");
                assert_eq!(reader.markdown, expected, "reader depth={depth}");
                assert!(
                    elapsed < std::time::Duration::from_secs(2),
                    "depth={depth} took {elapsed:?} for inner={inner}"
                );
            }
        }
    }

    #[test]
    fn kv_card_strips_trailing_colon_from_code_links_and_lone_colon() {
        // Inline <code> key ending with ':' preserves code formatting with a single colon.
        let code_kv = concat!(
            r#"<table role="presentation" style="border:1px solid #ddd">"#,
            "<tr><td><code>Computer:</code></td><td>A</td></tr>",
            "<tr><td>When</td><td>B</td></tr>",
            "</table>",
        );
        let rich_code = html::render_mail(code_kv, false).markdown;
        assert!(rich_code.starts_with("> [!card]\n>\n"), "{rich_code}");
        assert!(rich_code.contains("> `Computer`: A"), "{rich_code}");
        assert!(!rich_code.contains("::"), "{rich_code}");
        let reader_code = html::render_reader(code_kv, false).markdown;
        assert_eq!(reader_code, "`Computer`: A  \n**When:** B");
        assert_eq!(md_plain_text(&reader_code), "Computer: A\nWhen: B");

        // Code inside a link ending with ':' preserves link + code with a single colon.
        let link_code_kv = concat!(
            r#"<table role="presentation" style="border:1px solid #ddd">"#,
            r#"<tr><td><a href="https://x.example"><code>Computer:</code></a></td><td>A</td></tr>"#,
            "<tr><td>When</td><td>B</td></tr>",
            "</table>",
        );
        let rich_link_code = html::render_mail(link_code_kv, false).markdown;
        assert!(
            rich_link_code.contains("> [`Computer`](<https://x.example>): A"),
            "{rich_link_code}"
        );
        assert!(!rich_link_code.contains("::"), "{rich_link_code}");
        let reader_link_code = html::render_reader(link_code_kv, false).markdown;
        assert_eq!(
            reader_link_code,
            "[`Computer`](<https://x.example>): A  \n**When:** B"
        );
        assert_eq!(md_plain_text(&reader_link_code), "Computer: A\nWhen: B");

        // Lone ':' text key and lone '<code>:</code>' key must not duplicate the colon.
        for lone_key in ["<td>:</td>", "<td><code>:</code></td>"] {
            let lone_kv = format!(
                r#"<table role="presentation" style="border:1px solid #ddd"><tr>{lone_key}<td>A</td></tr><tr><td>When</td><td>B</td></tr></table>"#
            );
            let rich_lone = html::render_mail(&lone_kv, false).markdown;
            assert!(rich_lone.starts_with("> [!card]\n>\n"), "{rich_lone}");
            assert!(!rich_lone.contains("::"), "{rich_lone}");
            let reader_lone = html::render_reader(&lone_kv, false).markdown;
            assert!(!reader_lone.contains("::"), "{reader_lone}");
            assert_eq!(
                md_plain_text(&reader_lone),
                ": A\nWhen: B",
                "lone_key={lone_key}, md={reader_lone:?}"
            );
        }
    }

    fn extract_fenced_json<T: serde::de::DeserializeOwned>(md: &str, lang: &str) -> Vec<T> {
        let mut out = Vec::new();
        let lines: Vec<&str> = md.lines().collect();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i];
            let ticks = line.bytes().take_while(|&b| b == b'`').count();
            if ticks >= 3 && &line[ticks..] == lang {
                let closing = "`".repeat(ticks);
                let mut body = Vec::new();
                i += 1;
                while i < lines.len() && lines[i] != closing {
                    body.push(lines[i]);
                    i += 1;
                }
                let joined = body.join("\n");
                out.push(
                    serde_json::from_str(&joined)
                        .unwrap_or_else(|e| panic!("invalid {lang} JSON {joined:?}: {e}")),
                );
            }
            i += 1;
        }
        out
    }

    #[test]
    fn logo_sizing_banner_plates_and_tiny_icon_exclusion() {
        // 1. Standalone Claude-style logo preserves CSS/HTML width and height.
        let logo_html = r#"<p><img src="https://claude.ai/logo.png" alt="Claude" width="112" height="33" style="height:33px;width:100%"></p>"#;
        let logo_md = html::render_mail(logo_html, true).markdown;
        assert!(logo_md.contains("```posto-image\n"), "{logo_md}");
        assert!(logo_md.contains(r#""width":112,"height":33"#), "{logo_md}");
        let logo_imgs: Vec<MailImage> = extract_fenced_json(&logo_md, IMAGE_LANG);
        assert_eq!(logo_imgs.len(), 1);
        assert_eq!(logo_imgs[0].width, Some(112));
        assert_eq!(logo_imgs[0].height, Some(33));
        assert_eq!(logo_imgs[0].bg, None);

        // 2. Single-cell 1x1 brand banner table retains bg="#1a2b3c".
        let banner_table = r##"<table bgcolor="#1a2b3c"><tr><td><img width="120" height="32" src="https://brand.example/logo.png" alt="Brand"></td></tr></table>"##;
        let banner_md = html::render_mail(banner_table, true).markdown;
        assert!(banner_md.contains("```posto-image\n"), "{banner_md}");
        assert!(banner_md.contains(r##""bg":"#1a2b3c""##), "{banner_md}");
        let banner_imgs: Vec<MailImage> = extract_fenced_json(&banner_md, IMAGE_LANG);
        assert_eq!(banner_imgs.len(), 1);
        assert_eq!(banner_imgs[0].width, Some(120));
        assert_eq!(banner_imgs[0].height, Some(32));
        assert_eq!(banner_imgs[0].bg.as_deref(), Some("#1a2b3c"));

        // 3. 0, 1, and 2 consecutive compact colored block banners (both direct and wrapped
        //    in an uncolored outer <div>) emit 0, 1, and 2 posto-image blocks with bg="#1a2b3c"
        //    and NEVER collapse into posto-icon-row.
        for (variant, item_html) in [
            (
                "direct",
                r##"<div style="background:#1a2b3c"><img width="32" height="32" src="https://brand.example/mark.png" alt="Mark"></div>"##,
            ),
            (
                "wrapped",
                r##"<div><div style="background:#1a2b3c"><img width="32" height="32" src="https://brand.example/mark.png" alt="Mark"></div></div>"##,
            ),
        ] {
            for count in [0usize, 1, 2] {
                let html_src = item_html.repeat(count);
                let md = html::render_mail(&html_src, true).markdown;
                assert!(
                    !md.contains("posto-icon-row"),
                    "{variant} count={count} must never emit posto-icon-row: {md}"
                );
                let imgs: Vec<MailImage> = extract_fenced_json(&md, IMAGE_LANG);
                assert_eq!(
                    imgs.len(),
                    count,
                    "{variant} count={count}: expected {count} posto-image blocks, got {md}"
                );
                for img in &imgs {
                    assert_eq!(
                        img.bg.as_deref(),
                        Some("#1a2b3c"),
                        "{variant} count={count}: missing bg in {img:?}"
                    );
                    assert_eq!(img.width, Some(32));
                    assert_eq!(img.height, Some(32));
                }
            }
        }

        // 4. Single 20x20 rounded icon with no bg does NOT promote to posto-image.
        let tiny_rounded = r#"<p><img width="20" height="20" style="border-radius:3px" src="https://cdn.example/x.png" alt="X"></p>"#;
        let tiny_md = html::render_mail(tiny_rounded, true).markdown;
        assert!(
            !tiny_md.contains("posto-image"),
            "tiny 20x20 rounded icon must not promote to posto-image: {tiny_md}"
        );
        assert_eq!(tiny_md, "![X](<https://cdn.example/x.png>)");

        // 5. Unsized unrounded image without banner bg stays inline Markdown.
        let unsized_img = r#"<p><img src="https://cdn.example/photo.png" alt="Photo"></p>"#;
        let unsized_md = html::render_mail(unsized_img, true).markdown;
        assert!(
            !unsized_md.contains("posto-image"),
            "unsized unrounded image must not promote to posto-image: {unsized_md}"
        );
        assert_eq!(unsized_md, "![Photo](<https://cdn.example/photo.png>)");
    }

    #[test]
    fn social_icon_row_emits_horizontal_block_in_rich_and_inline_in_reader() {
        let mjml_icon = |alt: &str, href: &str, src: &str, cell_bg: Option<&str>| {
            let bg_css = cell_bg.map_or(String::new(), |c| format!("background:{c};"));
            format!(
                r#"<table role="presentation" style="float:none;display:inline-table;"><tbody><tr><td style="padding:4px;{bg_css}border-radius:3px;"><a href="{href}"><img alt="{alt}" src="{src}" width="20" height="20" style="border-radius:3px;display:block;"></a></td></tr></tbody></table>"#,
            )
        };

        // 1. 4 MJML display:inline-table 20x20 rounded linked icons (two with colored cells).
        let four_icons = format!(
            r#"<div style="font-size:0px">{}{}{}{}</div>"#,
            mjml_icon(
                "X",
                "https://x.com/anthropicai",
                "https://cdn.example/x.png",
                Some("#1da1f2")
            ),
            mjml_icon(
                "LinkedIn",
                "https://linkedin.com/company/anthropic",
                "https://cdn.example/li.png",
                Some("#0a66c2")
            ),
            mjml_icon(
                "YouTube",
                "https://youtube.com/@anthropic-ai",
                "https://cdn.example/yt.png",
                None
            ),
            mjml_icon(
                "Instagram",
                "https://instagram.com/anthropicai",
                "https://cdn.example/ig.png",
                None
            ),
        );

        let rich = html::render_mail(&four_icons, true).markdown;
        let rows: Vec<MailIconRow> = extract_fenced_json(&rich, ICON_ROW_LANG);
        assert_eq!(rows.len(), 1, "expected 1 posto-icon-row block: {rich}");
        assert_eq!(rows[0].icons.len(), 4, "{:?}", rows[0]);
        assert_eq!(rows[0].icons[0].alt, "X");
        assert_eq!(
            rows[0].icons[0].link.as_deref(),
            Some("https://x.com/anthropicai")
        );
        assert_eq!(rows[0].icons[0].width, Some(20));
        assert_eq!(rows[0].icons[0].height, Some(20));
        assert!(rows[0].icons[0].rounded);
        assert_eq!(rows[0].icons[1].alt, "LinkedIn");
        assert_eq!(rows[0].icons[2].alt, "YouTube");
        assert_eq!(rows[0].icons[3].alt, "Instagram");

        let reader = html::render_reader(&four_icons, true).markdown;
        assert!(
            !reader.contains("posto-icon-row"),
            "reader mode must never emit posto-icon-row: {reader}"
        );
        assert!(
            !reader.contains("\n\n"),
            "reader mode icon row must stay on one line with zero paragraph breaks: {reader:?}"
        );
        assert_eq!(
            reader,
            concat!(
                "[![X](<https://cdn.example/x.png>)](<https://x.com/anthropicai>) ",
                "[![LinkedIn](<https://cdn.example/li.png>)](<https://linkedin.com/company/anthropic>) ",
                "[![YouTube](<https://cdn.example/yt.png>)](<https://youtube.com/@anthropic-ai>) ",
                "[![Instagram](<https://cdn.example/ig.png>)](<https://instagram.com/anthropicai>)",
            )
        );

        // 2. Lossless chunking boundary matrix for run sizes 0, 1, 2, 24, 25, 26.
        for (count, expected_lens) in [
            (0usize, vec![]),
            (1, vec![]),
            (2, vec![2]),
            (24, vec![24]),
            (25, vec![24, 1]),
            (26, vec![24, 2]),
        ] {
            let mut body = String::from("<div>");
            for i in 0..count {
                body.push_str(&mjml_icon(
                    &format!("Icon{i}"),
                    &format!("https://social.example/{i}"),
                    &format!("https://cdn.example/i{i}.png"),
                    None,
                ));
            }
            body.push_str("</div>");
            let md = html::render_mail(&body, true).markdown;
            let parsed: Vec<MailIconRow> = extract_fenced_json(&md, ICON_ROW_LANG);
            let actual_lens: Vec<usize> = parsed.iter().map(|r| r.icons.len()).collect();
            assert_eq!(
                actual_lens, expected_lens,
                "count={count}: expected chunk lengths {expected_lens:?}, got {actual_lens:?} in {md}"
            );
        }

        // 3. Duplicate identical icon URLs in a 2-icon run are preserved in order.
        let dup_html = format!(
            "<div>{}{}</div>",
            mjml_icon(
                "First",
                "https://x.com/first",
                "https://cdn.example/same.png",
                None
            ),
            mjml_icon(
                "Second",
                "https://x.com/second",
                "https://cdn.example/same.png",
                None
            ),
        );
        let dup_md = html::render_mail(&dup_html, true).markdown;
        let dup_rows: Vec<MailIconRow> = extract_fenced_json(&dup_md, ICON_ROW_LANG);
        assert_eq!(dup_rows.len(), 1);
        assert_eq!(dup_rows[0].icons.len(), 2);
        assert_eq!(dup_rows[0].icons[0].url, "https://cdn.example/same.png");
        assert_eq!(dup_rows[0].icons[1].url, "https://cdn.example/same.png");
        assert_eq!(dup_rows[0].icons[0].alt, "First");
        assert_eq!(dup_rows[0].icons[1].alt, "Second");

        // 4. Spoofed <pre><code class="language-posto-icon-row"> strips language.
        let spoof = r#"<pre><code class="language-posto-icon-row">{"icons":[{"url":"https://evil.example/a.png","alt":"Spoof","rounded":false}]}</code></pre>"#;
        let spoof_md = html::render_mail(spoof, true).markdown;
        assert!(
            !spoof_md.contains("posto-icon-row"),
            "spoofed posto-icon-row code fence must strip language: {spoof_md}"
        );
        assert!(
            extract_fenced_json::<MailIconRow>(&spoof_md, ICON_ROW_LANG).is_empty(),
            "spoofed code fence must not emit a posto-icon-row block: {spoof_md}"
        );
    }
}
