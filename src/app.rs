use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

use crate::{
    routes,
    services::{
        canvas::Canvas,
        canvas_history::CanvasHistory,
        canvas_timelapse::CanvasTimelapse,
        content_check::ContentCheck,
        moderation::{self, Moderation},
    },
};

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(flareapp::laravel::provider(flareapp::config!()));
        })
        .with_services(|app| {
            app.singleton(async |_| Canvas::load().await);
            app.singleton(async |_| CanvasHistory::load().await);
            app.singleton(async |_| CanvasTimelapse::load().await);
            app.singleton(async |_| Moderation::load().await);
            app.singleton(async |_| Ok(ContentCheck::default()));
        })
        .booted(async |app| {
            app.resolve::<Canvas>().await?;
            Ok(())
        })
        .with_routing(|routing, _| {
            routing
                .web(routes::web::routes)
                .routes(routes::web::files)
                .health("/up");
        })
        .with_commands(|commands, _| {
            commands.add::<moderation::moderate>();
        })
        .with_ticks(|ticks, _| {
            ticks
                .every(
                    5.seconds(),
                    async |moderation: Inject<Moderation>, canvas: Inject<Canvas>, history: Inject<CanvasHistory>| {
                        moderation.refresh(&canvas, &history).await
                    },
                )
                .name("canvas-moderation")
                .when(|host| host.is_server())
                .immediately()
                .run_on_shutdown();
            ticks
                .every(25.milliseconds(), async |canvas: Inject<Canvas>| {
                    canvas.flush().await;
                })
                .when(|host| host.is_server());
            ticks
                .every(100.milliseconds(), async |canvas: Inject<Canvas>| {
                    canvas.flush_cursors().await;
                })
                .when(|host| host.is_server());
            ticks
                .every(5.seconds(), async |canvas: Inject<Canvas>| canvas.snapshot().await)
                .when(|host| host.is_server())
                .run_on_shutdown();
            ticks
                .every(
                    1.minute(),
                    async |canvas: Inject<Canvas>, history: Inject<CanvasHistory>| history.capture(&canvas).await,
                )
                .name("capture-canvas-history")
                .when(|host| host.is_server())
                .immediately();
            ticks
                .every(
                    1.second(),
                    async |canvas: Inject<Canvas>, timelapse: Inject<CanvasTimelapse>| timelapse.record(&canvas).await,
                )
                .name("record-canvas-timelapse")
                .when(|host| host.is_server());
            ticks
                .every(10.minutes(), async |timelapse: Inject<CanvasTimelapse>| {
                    timelapse.upgrade().await
                })
                .name("upgrade-canvas-timelapse")
                .when(|host| host.is_server())
                .immediately();
            ticks
                .every(
                    1.minute(),
                    async |check: Inject<ContentCheck>,
                           canvas: Inject<Canvas>,
                           history: Inject<CanvasHistory>,
                           timelapse: Inject<CanvasTimelapse>| {
                        check.check(&canvas, &history, &timelapse).await
                    },
                )
                .name("check-canvas-content")
                .when(|host| host.is_server())
                .immediately();
            // Only runs at shutdown in practice, so a deploy saves the partial hour.
            ticks
                .every(8760.hours(), async |timelapse: Inject<CanvasTimelapse>| {
                    timelapse.finish().await
                })
                .name("finish-canvas-timelapse")
                .when(|host| host.is_server())
                .run_on_shutdown();
        })
}

pub fn create() -> Application {
    configure().create()
}
