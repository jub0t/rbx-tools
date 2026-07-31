fn main() {
    let path = std::env::args().nth(1).expect("usage: dump_props <file.rbxm>");
    let data = std::fs::read(path).unwrap();
    let dom = rbx_binary::from_reader(&data[..]).expect("parse");
    let mut stack = dom.root().children().to_vec();
    while let Some(r) = stack.pop() {
        let Some(i) = dom.get_by_ref(r) else { continue };
        stack.extend_from_slice(i.children());
        println!("-- instance class={} name={}", i.class, i.name);
        for (k, v) in i.properties.iter() {
            let s = format!("{v:?}");
            let s = if s.len() > 90 { format!("{}…", &s[..90]) } else { s };
            println!("     {k} = {s}");
        }
    }
}
