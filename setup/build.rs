fn main() {
    embed_resource::compile("../xl/assets/xl.rc", embed_resource::NONE).manifest_optional().expect("embed icon resource");
}
