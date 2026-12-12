fn main() {
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("app_icon.ico");
        res.set("ProductName", "Video Merger Pro");
        res.set("FileDescription", "Video Merger Pro");
        res.set("CompanyName", "MediaTools");
        res.set("LegalCopyright", "GPL-3.0");
        if let Err(e) = res.compile() {
            eprintln!("Warning: failed to compile Windows resource: {e}");
        }
    }
}
