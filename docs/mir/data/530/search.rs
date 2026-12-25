/// The cases of search.py. Put this at the end of `tests/executable_gate.rs` of the version to ask (it uses `findings_with` and `scope_class` of that file), then
/// `SEARCH=CASES.json cargo test --test executable_gate -- the_cases_of_the_search --nocapture`. Prints `SEARCH name unedited edited`: accepts, refuses, or error.
#[test]
fn the_cases_of_the_search() {
    let cases: Vec<(String, String)> = serde_json::from_str(&std::fs::read_to_string(std::env::var("SEARCH").unwrap()).unwrap()).unwrap();
    std::panic::set_hook(Box::new(|_| {}));
    for (name, source) in cases {
        let ask = |scoped: bool| {
            let found = std::panic::catch_unwind(|| if scoped { findings_with(&source, scope_class("N")) } else { findings(&source) });
            found.map_or("error", |f| if f.is_empty() { "accepts" } else { "refuses" })
        };
        println!("SEARCH\t{name}\t{}\t{}", ask(false), ask(true));
    }
}
