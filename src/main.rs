mod db;
mod router;
mod ui;
mod worker;

use anyhow::{anyhow, Result};
use std::{path::PathBuf, sync::Arc};
use tokio::runtime::Builder;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_target(false)
        .compact()
        .init();

    let database_path = std::env::var_os("ASCENSION_DB_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("." )).join("ascension_dreams.db"));
    let database = db::Database::open(&database_path)?;
    let provider_router = router::ProviderRouter::new(database.clone())?;
    let runtime = Arc::new(Builder::new_multi_thread().enable_all().build()?);

    let scheduler_db = database.clone();
    let scheduler_router = provider_router.clone();
    runtime.spawn(async move { worker::run_scheduler(scheduler_db, scheduler_router).await; });

    let context = ui::AppContext { db: database, router: Arc::new(provider_router), runtime };
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Ascension Dreams")
            .with_inner_size([1440.0_f32, 900.0_f32])
            .with_min_inner_size([980.0_f32, 620.0_f32]),
        ..Default::default()
    };
    eframe::run_native(
        "Ascension Dreams",
        options,
        Box::new(move |creation_context| Ok(Box::new(ui::MissionControlApp::new(creation_context, context.clone())))),
    ).map_err(|error| anyhow!("run native application: {error}"))?;
    Ok(())
}
