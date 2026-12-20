//! The "ASPECT RATIO (W:H)" row in the camera's button hints.
//!
//! The camera screen's layout (an RBF file) lists its hint rows as
//! uiScreenHotkeyBehavior items. When the camera opens, the mod hands the game
//! a copy of the layout with one more row (see layout_file.rs). The row's
//! message is rage__fwuiInputMessageMenuOption, which in the camera is the same
//! game control as the mod's Square (0xFBD7B3E6), so the row shows Square on a
//! pad and that control's key on a keyboard. Its visibility follows the
//! gallery row (the same bindings).
//!
//! The row's text is set once, from the layout. To change it while the camera
//! is open, the mod catches the row's label when the game gives it its text
//! (TEXT_CORE, rcx = label, rdx = text), and later, on the game's thread, calls
//! the game's own set-text for that label and marks it for redrawing.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The label's set-text core (rcx = label, rdx = text): every label text goes through it.
const TEXT_CORE: usize = 0xb8_5050;
/// push rsi; push rdi; push rbx; sub rsp, 0x20; mov rbx, [rcx + 0x190]
const TEXT_CORE_BYTES: [u8; 14] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x99, 0x90, 0x01, 0x00, 0x00];
/// The game's set-text (label, text), as its text messages call it.
const SET_TEXT: usize = 0xb8_4d20;
/// push rsi; sub rsp, 0x20; mov rsi, rcx; call TEXT_CORE
const SET_TEXT_BYTES: [u8; 13] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0xe8, 0x23, 0x03, 0x00, 0x00];
/// Marks a UI element for redrawing (element, flags).
const MARK: usize = 0x76_c100;
/// push rsi; push rdi; push rbx; sub rsp, 0x20; mov eax, [rcx + 0x14c]
const MARK_BYTES: [u8; 13] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x81, 0x4c, 0x01, 0x00, 0x00];
/// The flags the game's set-text marks a changed label with.
const MARK_FLAGS: u32 = 0x600;
/// A text label: its table (rva), and where it keeps its text.
const LABEL_VTABLE: usize = 0x61a_2c90;
const LABEL_TEXT: usize = 0x190;

const ROW_NAME: &[u8] = b"aspect_ratio";
const ROW_MESSAGE: &[u8] = b"rage__fwuiInputMessageMenuOption";
/// Every text the row shows starts with this.
const START: &[u8; 14] = b"ASPECT RATIO (";

static BASE: AtomicUsize = AtomicUsize::new(0);
/// The row's label, as last seen getting its text (0 = not seen).
static LABEL: AtomicUsize = AtomicUsize::new(0);
/// The text the row is to show, with its closing 0 (None = no row).
static WANT: Mutex<Option<Vec<u8>>> = Mutex::new(None);

/// Checks the game's code and puts the label catch in.
pub fn install(base: usize) -> Result<(), String> {
    let mut code = [0u8; 13];
    if !super::read(base + SET_TEXT, &mut code) || code != SET_TEXT_BYTES {
        return Err("the game's text setting code is not as expected".into());
    }
    if !super::read(base + MARK, &mut code) || code != MARK_BYTES {
        return Err("the game's redraw code is not as expected".into());
    }
    super::layout_file::hook_entry(base + TEXT_CORE, &TEXT_CORE_BYTES, text_set as extern "C" fn(usize, usize) as usize, super::layout_file::After::Continue)
        .map_err(|e| format!("the game's label text code: {e}"))?;
    BASE.store(base, Ordering::Release);
    Ok(())
}

/// The shape the row is to show (None: no row, e.g. only one shape is on).
pub fn want(shape: Option<(u32, u32)>) {
    let text = shape.map(|(w, h)| {
        let mut t = format!("ASPECT RATIO ({w}:{h})").into_bytes();
        t.push(0);
        t
    });
    if let Ok(mut now) = WANT.lock()
        && *now != text
    {
        *now = text;
    }
}

/// The camera closed: its labels are gone.
pub fn forget() {
    LABEL.store(0, Ordering::Relaxed);
}

/// Before each label text is set: notes the row's label.
extern "C" fn text_set(label: usize, text: usize) {
    let mut head = [0u8; 14];
    if label != 0 && text != 0 && super::read(text, &mut head) && head == *START {
        LABEL.store(label, Ordering::Relaxed);
    }
}

/// On the game's thread while the camera is up: puts the wanted text on the row.
pub fn refresh() {
    let (base, label) = (BASE.load(Ordering::Acquire), LABEL.load(Ordering::Relaxed));
    if base == 0 || label == 0 {
        return;
    }
    let Ok(want) = WANT.try_lock() else { return };
    let Some(want) = want.as_ref() else { return };
    let mut table = [0u8; 8];
    let mut at = [0u8; 8];
    let mut shown = [0u8; 40];
    if !super::read(label, &mut table)
        || usize::from_le_bytes(table) != base + LABEL_VTABLE
        || !super::read(label + LABEL_TEXT, &mut at)
        || !super::read(usize::from_le_bytes(at), &mut shown)
        || !shown.starts_with(START)
    {
        // Not the row's label any more.
        LABEL.store(0, Ordering::Relaxed);
        return;
    }
    if shown.starts_with(want) {
        return;
    }
    // SAFETY: the game's own functions (checked bytes) on a live label of the
    // type they belong to (checked table), with a 0-ended text, on the game's thread.
    unsafe {
        let set_text = std::mem::transmute::<usize, extern "C" fn(usize, *const u8) -> u8>(base + SET_TEXT);
        let mark = std::mem::transmute::<usize, extern "C" fn(usize, u32)>(base + MARK);
        set_text(label, want.as_ptr());
        mark(label, MARK_FLAGS);
    }
}

/// The layout the game is to use for the camera (None = the game's own).
pub fn camera_layout(game: &[u8]) -> Option<Vec<u8>> {
    if let Some(test) = super::layout_file::test_file() {
        return Some(test);
    }
    if BASE.load(Ordering::Acquire) == 0 {
        return None;
    }
    let text = WANT.lock().ok()?.clone()?;
    with_row(game, &text[..text.len() - 1])
}

/// The game's layout with the row added after the filter row.
pub fn with_row(game: &[u8], text: &[u8]) -> Option<Vec<u8>> {
    if game.windows(ROW_NAME.len()).any(|w| w == ROW_NAME) {
        return None;
    }
    let (mut top, head) = rbf::decode(game)?;
    let behaviors = rbf::find_mut(&mut top, &|n| n.name == b"Behaviors" && n.children.iter().any(|c| c.name == b"Item"))?;
    let gallery = behaviors.children.iter().find(|c| c.name == b"Item" && named(c, b"gallery"))?;
    let row = rbf::Node {
        x: gallery.x,
        attrs: gallery.attrs.clone(),
        children: vec![rbf::Node::text(b"Name", ROW_NAME), rbf::Node::text(b"RawHintText", text), rbf::Node::text(b"Message", ROW_MESSAGE)],
        ..rbf::Node::new(b"Item")
    };
    let at = behaviors.children.iter().position(|c| c.name == b"Item" && named(c, b"filters")).map_or(behaviors.children.len(), |i| i + 1);
    behaviors.children.insert(at, row);
    // Shown and enabled when the gallery row is.
    let binding = rbf::find_mut(&mut top, &|n| n.name == b"BindingSet")?;
    let links = rbf::find_mut(binding, &|n| n.name == b"LinkRequests")?;
    for member in ["HintVisible", "Enabled"] {
        let path = |name: &str| {
            let mut p = format!("BehaviorSet.Behaviors.{name}.{member}").into_bytes();
            p.push(0);
            p
        };
        let from = path("gallery");
        let i = links.children.iter().position(|item| link_path(item) == Some(&from))?;
        let mut copy = links.children[i].clone();
        let member_path = rbf::find_mut(&mut copy, &|n| n.name == b"MemberPath")?;
        rbf::find_mut(member_path, &|n| n.name == b"Path")?.text = Some(path("aspect_ratio"));
        links.children.insert(i + 1, copy);
    }
    rbf::encode(&top, head)
}

fn named(item: &rbf::Node, name: &[u8]) -> bool {
    item.children.iter().any(|k| k.name == b"Name" && k.text.as_deref().is_some_and(|t| t.strip_suffix(b"\0") == Some(name)))
}

fn link_path(item: &rbf::Node) -> Option<&Vec<u8>> {
    let member = item.children.iter().find(|c| c.name == b"MemberPath")?;
    member.children.iter().find(|c| c.name == b"Path")?.text.as_ref()
}

/// The game's binary layout files ("RBF0"): a tree of named elements. Names
/// are stored once, at first use, and later referred to by their index.
pub mod rbf {
    #[derive(Clone, Debug, PartialEq)]
    pub struct Node {
        pub name: Vec<u8>,
        /// 0 = an element; else a value of this type (its bytes in `value`).
        pub kind: u8,
        pub value: Vec<u8>,
        pub x: u32,
        /// (name, type, value bytes)
        pub attrs: Vec<(Vec<u8>, u8, Vec<u8>)>,
        pub text: Option<Vec<u8>>,
        pub children: Vec<Node>,
    }

    impl Node {
        pub fn new(name: &[u8]) -> Node {
            Node { name: name.to_vec(), kind: 0, value: Vec::new(), x: 0, attrs: Vec::new(), text: None, children: Vec::new() }
        }

        /// An element holding a text (a 0 is put after it).
        pub fn text(name: &[u8], text: &[u8]) -> Node {
            let mut t = text.to_vec();
            t.push(0);
            Node { text: Some(t), ..Node::new(name) }
        }
    }

    pub fn find_mut<'a>(n: &'a mut Node, want: &dyn Fn(&Node) -> bool) -> Option<&'a mut Node> {
        if want(n) {
            return Some(n);
        }
        for c in n.children.iter_mut() {
            if let Some(found) = find_mut(c, want) {
                return Some(found);
            }
        }
        None
    }

    struct Reader<'a> {
        b: &'a [u8],
        p: usize,
        names: Vec<Vec<u8>>,
    }

    impl Reader<'_> {
        fn take(&mut self, n: usize) -> Option<&[u8]> {
            let s = self.b.get(self.p..self.p.checked_add(n)?)?;
            self.p += n;
            Some(s)
        }
        fn u8(&mut self) -> Option<u8> {
            Some(self.take(1)?[0])
        }
        fn u16(&mut self) -> Option<usize> {
            Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?) as usize)
        }
        fn u32(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn name(&mut self, index: u8) -> Option<Vec<u8>> {
            let index = index as usize;
            if index == self.names.len() {
                let n = self.u16()?;
                let name = self.take(n)?.to_vec();
                self.names.push(name);
            }
            self.names.get(index).cloned()
        }
        fn value(&mut self, kind: u8) -> Option<Vec<u8>> {
            let n = match kind {
                0x10 | 0x40 => 8,
                0x20 | 0x30 => 0,
                0x60 => {
                    let n = self.u16()?;
                    self.p -= 2;
                    n + 2
                }
                _ => return None,
            };
            Some(self.take(n)?.to_vec())
        }
    }

    /// The top element and the header's number; None if the bytes are not a whole RBF0 file.
    pub fn decode(b: &[u8]) -> Option<(Node, u32)> {
        if b.get(..6)? != b"RBF0\xfb\xff" {
            return None;
        }
        let mut r = Reader { b, p: 6, names: Vec::new() };
        let head = r.u32()?;
        let n = r.u16()?;
        let mut top = Node::new(r.take(n)?);
        r.names.push(top.name.clone());
        top.x = r.u32()?;
        if r.u16()? != 0 {
            return None;
        }
        let mut stack = vec![top];
        loop {
            let index = r.u8()?;
            if index == 0xff {
                if r.u8()? != 0xff {
                    return None;
                }
                let done = stack.pop()?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(done),
                    None => return (r.p == b.len()).then_some((done, head)),
                }
                continue;
            }
            if index == 0xfd {
                if r.u8()? != 0xff {
                    return None;
                }
                let n = usize::try_from(i32::from_le_bytes(r.take(4)?.try_into().ok()?)).ok()?;
                let text = r.take(n)?.to_vec();
                stack.last_mut()?.text = Some(text);
                continue;
            }
            let kind = r.u8()?;
            let name = r.name(index)?;
            if kind == 0 {
                let mut node = Node::new(&name);
                node.x = r.u32()?;
                for _ in 0..r.u16()? {
                    let (ai, at) = (r.u8()?, r.u8()?);
                    let an = r.name(ai)?;
                    let v = r.value(at)?;
                    node.attrs.push((an, at, v));
                }
                stack.push(node);
            } else {
                let value = r.value(kind)?;
                stack.last_mut()?.children.push(Node { kind, value, ..Node::new(&name) });
            }
        }
    }

    struct Writer {
        out: Vec<u8>,
        names: Vec<Vec<u8>>,
    }

    impl Writer {
        fn name(&mut self, name: &[u8], kind: u8) -> Option<()> {
            match self.names.iter().position(|n| n == name) {
                Some(i) => self.out.extend([i as u8, kind]),
                None => {
                    let i = self.names.len();
                    if i >= 0xfd {
                        return None;
                    }
                    self.names.push(name.to_vec());
                    self.out.extend([i as u8, kind]);
                    self.out.extend((u16::try_from(name.len()).ok()?).to_le_bytes());
                    self.out.extend(name);
                }
            }
            Some(())
        }
        fn text(&mut self, text: &Option<Vec<u8>>) -> Option<()> {
            if let Some(t) = text {
                self.out.extend([0xfd, 0xff]);
                self.out.extend(i32::try_from(t.len()).ok()?.to_le_bytes());
                self.out.extend(t);
            }
            Some(())
        }
        fn element(&mut self, n: &Node) -> Option<()> {
            if n.kind != 0 {
                self.name(&n.name, n.kind)?;
                self.out.extend(&n.value);
                return Some(());
            }
            self.name(&n.name, 0)?;
            self.out.extend(n.x.to_le_bytes());
            self.out.extend(u16::try_from(n.attrs.len()).ok()?.to_le_bytes());
            for (name, kind, value) in &n.attrs {
                self.name(name, *kind)?;
                self.out.extend(value);
            }
            self.text(&n.text)?;
            for c in &n.children {
                self.element(c)?;
            }
            self.out.extend([0xff, 0xff]);
            Some(())
        }
    }

    pub fn encode(top: &Node, head: u32) -> Option<Vec<u8>> {
        let mut w = Writer { out: b"RBF0\xfb\xff".to_vec(), names: vec![top.name.clone()] };
        w.out.extend(head.to_le_bytes());
        w.out.extend(u16::try_from(top.name.len()).ok()?.to_le_bytes());
        w.out.extend(&top.name);
        w.out.extend(top.x.to_le_bytes());
        w.out.extend(0u16.to_le_bytes());
        w.text(&top.text)?;
        for c in &top.children {
            w.element(c)?;
        }
        w.out.extend([0xff, 0xff]);
        Some(w.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The camera layout as the game had it in memory (1.0.2.1), when present.
    fn game_layout() -> Option<Vec<u8>> {
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/research/live-scripts/layout_live.rbf")).ok()
    }

    #[test]
    fn layout_round_trip() {
        let Some(b) = game_layout() else { return };
        let (top, head) = rbf::decode(&b).unwrap();
        assert_eq!(rbf::encode(&top, head).unwrap(), b);
    }

    #[test]
    fn adds_the_row() {
        let Some(b) = game_layout() else { return };
        let made = with_row(&b, b"ASPECT RATIO (16:9)").unwrap();
        let (top, _) = rbf::decode(&made).unwrap();
        let mut top = top;
        let behaviors = rbf::find_mut(&mut top, &|n| n.name == b"Behaviors" && n.children.iter().any(|c| c.name == b"Item")).unwrap();
        let names: Vec<bool> = behaviors.children.iter().map(|c| named(c, b"aspect_ratio")).collect();
        let filters = behaviors.children.iter().position(|c| named(c, b"filters")).unwrap();
        assert_eq!(names.iter().filter(|x| **x).count(), 1);
        assert!(names[filters + 1]);
        let text = String::from_utf8_lossy(&made);
        assert!(text.contains("BehaviorSet.Behaviors.aspect_ratio.HintVisible"));
        assert!(text.contains("BehaviorSet.Behaviors.aspect_ratio.Enabled"));
        // Not added twice.
        assert!(with_row(&made, b"ASPECT RATIO (1:1)").is_none());
    }

    #[test]
    fn small_file() {
        // <A><B>hi</B><C v=7/></A>
        let mut b = b"RBF0\xfb\xff\x01\x00\x00\x00\x01\x00A\x00\x00\x00\x00\x00\x00".to_vec();
        b.extend(b"\x01\x00\x01\x00B\x05\x00\x00\x00\x00\x00");
        b.extend(b"\xfd\xff\x03\x00\x00\x00hi\x00\xff\xff");
        b.extend(b"\x02\x10\x01\x00C\x07\x00\x00\x00\x00\x00\x00\x00\xff\xff");
        let (top, head) = rbf::decode(&b).unwrap();
        assert_eq!(head, 1);
        assert_eq!(top.children[0].name, b"B");
        assert_eq!(top.children[0].x, 5);
        assert_eq!(top.children[0].text.as_deref(), Some(&b"hi\0"[..]));
        assert_eq!(top.children[1].kind, 0x10);
        assert_eq!(rbf::encode(&top, head).unwrap(), b);
        assert!(rbf::decode(&b[..b.len() - 1]).is_none());
    }
}
