use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=model-figures");
    let mut files: Vec<_> = fs::read_dir("model-figures")
        .expect("model figures directory")
        .map(|entry| entry.expect("model figures entry").path())
        .collect();
    files.sort();
    let mut code = String::from("&[\n");
    for path in files {
        assert!(path.is_file() && path.extension().is_some_and(|ext| ext == "json"));
        let name = path.file_name().unwrap().to_str().unwrap();
        let data = fs::read_to_string(&path).expect("model figures JSON");
        code.push_str(&format!("({name:?}, {data:?}),\n"));
    }
    code.push_str("]\n");
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("model_figures.rs"),
        code,
    )
    .expect("embed model figures");
}
