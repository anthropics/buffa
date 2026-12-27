use buffa_build::Config;

#[test]
fn compiles_more_files_than_fit_on_a_windows_command_line() {
    const FILES: usize = 300;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proto");
    let package_dir = root.join("acme/platform/services/billing/invoices/adjustments/v1");
    std::fs::create_dir_all(&package_dir).unwrap();
    let files: Vec<_> = (0..FILES)
        .map(|i| {
            let file = package_dir.join(format!("customer_account_adjustment_resource_{i}.proto"));
            let source = format!(
                "syntax = \"proto3\";\npackage acme.v1;\nmessage Resource{i} {{ int32 id = 1; }}\n"
            );
            std::fs::write(&file, source).unwrap();
            file
        })
        .collect();
    let length: usize = files.iter().map(|file| file.as_os_str().len() + 1).sum();
    assert!(length > 32_767, "the file names fit on a command line");

    let out = dir.path().join("out");
    Config::new()
        .files(&files)
        .includes(&[root])
        .out_dir(&out)
        .compile()
        .unwrap();

    let last = FILES - 1;
    let generated = out.join(format!(
        "acme.platform.services.billing.invoices.adjustments.v1.customer_account_adjustment_resource_{last}.rs"
    ));
    assert!(std::fs::read_to_string(generated)
        .unwrap()
        .contains(&format!("pub struct Resource{last}")));
}
