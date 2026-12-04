//! TydomBridge - MQTT Bridge for Tydom devices

use tydombridge::tydom;
// use tydombridge::bridge::MqttStore;
use tydombridge::mqtt::MqttPublisher;
use tydombridge::activity_log::ActivityLog;
use log::{error, info};
use std::sync::Arc;
extern crate libc;


#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Init logger first
    logger::init();

    // ── Single-instance guard ─────────────────────────────────────────────────
    // Two live instances would each open a Tydom WebSocket session (the box accepts
    // only one) and collide on the fixed MQTT client_id — session flapping on the
    // broker. Hold an exclusive, non-blocking flock for the whole process lifetime.
    // If the lock is already held, another instance is live: exit so the
    // supervisor (the add-on's run.sh loop) retries later (during an upgrade the
    // old process exits and releases the lock, then the respawn succeeds).
    // The fd is kept open by binding it for the rest of main().
    let _instance_lock = {
        use std::os::unix::io::AsRawFd;
        // In the data volume, so a second container started on the same
        // volume by mistake is refused too.
        let path_buf = tydombridge::bridge::config::data_dir().join("tydombridge.lock");
        let path = path_buf.display().to_string();
        let path = path.as_str();
        match std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(path) {
            Ok(f) => {
                let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if rc != 0 {
                    error!("Another tydombridge instance already holds {} — exiting", path);
                    std::process::exit(1);
                }
                Some(f)
            }
            Err(e) => {
                // Lock file uncreatable (e.g. /var/run not writable) — warn and continue
                // rather than block a safety-critical service from starting at all.
                log::warn!("Single-instance lock unavailable ({}): {} — continuing", path, e);
                None
            }
        }
    };

    // ──────────────────────────────────────────────────────────────────────────

    let config = tydombridge::bridge::Config::from_env()?;

    // ── Activity Log ────────────────────────────────────────────────────────────
    let activity_log = Arc::new(ActivityLog::new(
        tydombridge::bridge::config::data_dir().join("activity.json")
    ));

    // ── Listen mode: raw WebSocket logging for debugging push events ──────────
    // Set TYDOM_LISTEN_MODE=1 and TYDOM_LISTEN_MINUTES=N (default 10).
    // Move your shutters / trigger alarm while running to see what Tydom pushes.
    if std::env::var("TYDOM_LISTEN_MODE").as_deref() == Ok("1") {
        let minutes: u64 = std::env::var("TYDOM_LISTEN_MINUTES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(10);
        info!("=== LISTEN MODE: recording Tydom WebSocket push for {} min ===", minutes);
        let tydom = Arc::new(tydom::TydomApi::new(config.to_tydom_config(), activity_log.clone()));
        tydom.listen_and_log(std::time::Duration::from_secs(minutes * 60)).await;
        info!("=== LISTEN MODE: done ===");
        return Ok(());
    }
    // ─────────────────────────────────────────────────────────────────────────

    // Validate configuration — log warning only, never exit (would crash-loop the supervisor)
    if let Err(e) = config.validate() {
        log::warn!("Configuration incomplete: {} — service will start but Tydom connection will fail until set in the add-on's options", e);
    }

    info!("TydomBridge v{}", env!("CARGO_PKG_VERSION"));

    // Core bridge
    let bridge = Arc::new(tydombridge::bridge::Bridge::new(config.alarm.clone(), config.watchdog.clone()));

    // ── MQTT Publisher ────────────────────────────────────────────────────────
    let mqtt_publisher = Arc::new(MqttPublisher::new(config.mqtt.topic_prefix.clone(), activity_log.clone()));
    mqtt_publisher.set_bridge(bridge.clone()).await;

    // Connect to MQTT broker if enabled (in background, non-blocking)
    if config.mqtt.enabled {
        let broker_host = config.mqtt.broker.clone();
        let broker_port = config.mqtt.port;
        let mqtt_username = config.mqtt.username.clone();
        let mqtt_password = config.mqtt.password.clone();
        let mqtt_publisher_clone = mqtt_publisher.clone();
        tokio::spawn(async move {
            let mut backoff = 2;
            loop {
                info!("Connecting to MQTT broker: {}:{}", broker_host, broker_port);
                let error_str = {
                    let result = mqtt_publisher_clone.connect(
                        &broker_host,
                        broker_port,
                        mqtt_username.as_deref(),
                        mqtt_password.as_deref(),
                    ).await;
                    match result {
                        Ok(_) => None,
                        Err(e) => Some(e.to_string()),
                    }
                };

                if let Some(e_str) = error_str {
                    error!("MQTT connection failed: {}. Retrying in {}s", e_str, backoff);
                    tokio::time::sleep(tokio::time::Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(30);
                } else {
                    info!("MQTT connected");
                    break;
                }
            }
        });
    }

    // Log démarrage dans l'historique d'activité
    bridge.log_activity("info", "system",
        &format!("Démarrage TydomBridge v{}", env!("CARGO_PKG_VERSION"))).await;

    // Tydom client
    let tydom = Arc::new(tydombridge::tydom::client::TydomApi::new(config.to_tydom_config(), activity_log.clone()));

    // Alarm workarounds
    let alarm = Arc::new(tydombridge::alarm::AlarmWorkarounds::new(
        bridge.clone(),
        tydom.clone(),
        config.alarm.clone(),
    ));

    // Start Tydom polling
    let _tydom_client = tydombridge::tydom::TydomClient::start(
        bridge.clone(),
        tydom.clone(),
        alarm.clone(),
        mqtt_publisher.clone(),
        activity_log.clone(),
    );

    // Metrics task: publish {prefix}/metrics every 60s (only when MQTT enabled)
    if config.mqtt.enabled {
        let metrics_publisher = mqtt_publisher.clone();
        let metrics_bridge = bridge.clone();
        let metrics_alarm = alarm.clone();
        let metrics_log = activity_log.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(60));
            loop {
                interval.tick().await;
                metrics_publisher.publish_metrics(&metrics_bridge, &metrics_alarm, metrics_log.app_uptime_secs()).await;
            }
        });
    }

    // Clone bridge for each task
    let bridge_for_http = bridge.clone();

    // Wrap config in Arc
    let config = Arc::new(config);

    // HTTP server
    let config_for_http = Arc::clone(&config);
    let tydom_for_http = tydom.clone();
    let mqtt_publisher_for_http = mqtt_publisher.clone();
    let activity_log_for_http = activity_log.clone();
    let alarm_for_http = (*alarm).clone();
    let _http_handle = tokio::spawn(async move {
        if let Err(e) = tydombridge::http_server::start(
            bridge_for_http,
            config_for_http,
            tydom_for_http,
            mqtt_publisher_for_http,
            activity_log_for_http,
            alarm_for_http,
        ).await {
            log::error!("HTTP server failed: {}", e);
        }
    });

    // Run forever — wait for SIGTERM (from the HA Supervisor, through run.sh),
    // SIGINT (Ctrl-C), or SIGHUP: a clean exit, and run.sh starts the bridge
    // again with the add-on's current options.
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sighup  = signal(SignalKind::hangup())?;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => { info!("SIGINT reçu — arrêt"); },
            _ = sigterm.recv()          => { info!("SIGTERM reçu — arrêt"); },
            _ = sighup.recv()           => { info!("SIGHUP reçu — rechargement config (exit → run.sh relance)"); },
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;

    info!("Shutting down (signal reçu)...");

    Ok(())
}

mod logger {
    use std::sync::Once;

    static INIT: Once = Once::new();

    pub fn init() {
        INIT.call_once(|| {
            // Use RUST_LOG if set, otherwise default to "info".
            // Note: filter_level() must NOT be called after from_default_env()
            // because it would override RUST_LOG directives.
            env_logger::Builder::from_env(
                env_logger::Env::default().default_filter_or("info")
            ).init();
        });
    }
}
