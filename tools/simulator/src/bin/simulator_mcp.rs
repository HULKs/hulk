fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;
    simulator::mcp::run()
}
