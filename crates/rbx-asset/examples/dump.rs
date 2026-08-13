//! Debug: print the instance tree of a .rbxm.
fn main() {
    let path = std::env::args().nth(1).expect("usage: dump <file.rbxm>");
    let data = std::fs::read(&path).unwrap();
    let dom = if data.starts_with(b"<roblox!") {
        rbx_binary::from_reader(&data[..]).unwrap()
    } else {
        rbx_xml::from_reader_default(&data[..]).unwrap()
    };
    fn walk(dom: &rbx_dom_weak::WeakDom, r: rbx_dom_weak::types::Ref, depth: usize) {
        let inst = dom.get_by_ref(r).unwrap();
        let props: Vec<String> = inst.properties.iter()
            .filter(|(k, _)| ["Size","size","Transparency","Shape","MeshId","AssetId","MeshData","InitialSize"].iter().any(|n| k.as_str().eq_ignore_ascii_case(n)))
            .map(|(k, v)| format!("{}={:?}", k, truncate(&format!("{v:?}")))).collect();
        println!("{}{} \"{}\" {}", "  ".repeat(depth), inst.class, inst.name, props.join(" "));
        for &c in inst.children() { walk(dom, c, depth + 1); }
    }
    fn truncate(s: &str) -> String { s.chars().take(90).collect() }
    for &c in dom.root().children() { walk(&dom, c, 0); }
}
