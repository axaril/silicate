use eframe::wgpu;
use egui_tiles::TileId;
use silicate_compositor::buffer::BufferDimensions;
use std::sync::mpsc::Sender;

use crate::app::AppEvent;
use crate::app::export::{self, LayerSource};
use crate::gui::toast::Toast;
use crate::platform::{self, BytesFormat, FileSource, SaveTarget};
use silica_gpu::ProcreateFile;
use silicate_compositor::pipeline::Pipeline;

pub struct Dialog {
    event_sender: Sender<AppEvent>,
}

impl Dialog {
    pub fn new(event_sender: Sender<AppEvent>) -> Self {
        Self { event_sender }
    }

    fn send_toast(&self, toast: Toast) {
        self.event_sender.send(AppEvent::Toast(toast)).ok();
    }

    pub async fn load_dialog(self, tabs: Option<TileId>) {
        let source = match FileSource::pick().await {
            Ok(Some(source)) => source,
            Ok(None) => {
                self.send_toast(Toast::info("Load cancelled."));
                return;
            }
            Err(err) => {
                log::error!("Failed to read file: {err}");
                self.send_toast(Toast::error("Failed to read file."));
                return;
            }
        };

        self.event_sender
            .send(AppEvent::LoadFile { source, tabs })
            .unwrap();
    }

    pub async fn save_dialog(
        self,
        device: wgpu::Device,
        queue: wgpu::Queue,
        copied_texture: wgpu::Texture,
    ) {
        let Some(target) = SaveTarget::pick_image().await else {
            self.send_toast(Toast::info("Export cancelled."));
            return;
        };
        let name = target.name();

        let dim = BufferDimensions::from_extent(copied_texture.size());
        let result = async {
            let image = crate::app::App::export(&copied_texture, &device, &queue, dim)
                .await
                .map_err(|err| err.to_string())?;
            let format = image::ImageFormat::from_path(&name).map_err(|err| err.to_string())?;
            let bytes = platform::run_on_workers(move || export::encode_image(&image, format))
                .await
                .map_err(|err| err.to_string())??;
            target.save(bytes).await
        }
        .await;

        match result {
            Ok(()) => self.send_toast(Toast::success(format!(
                "File {name} successfully exported."
            ))),
            Err(err) => self.send_toast(Toast::error(format!(
                "File {name} failed to export. Reason: {err}."
            ))),
        }
    }

    pub async fn export_layers_dialog(
        self,
        device: wgpu::Device,
        queue: wgpu::Queue,
        pipeline: Pipeline,
        file: ProcreateFile,
        source: LayerSource,
        format: BytesFormat,
    ) {
        let file_name = format!(
            "{}.{}",
            file.name.as_deref().unwrap_or("Untitled Artwork"),
            format.extension()
        );
        let Some(target) = SaveTarget::pick(&file_name, format).await else {
            self.send_toast(Toast::info("Export cancelled."));
            return;
        };
        let name = target.name();

        let exported = match format {
            BytesFormat::Zip => {
                export::export_layers(&device, &queue, &pipeline, source, &file).await
            }
            BytesFormat::Psd => {
                export::export_psd(&device, &queue, &pipeline, source, &file).await
            }
        };
        let result = match exported {
            Ok(bytes) => target.save(bytes).await,
            Err(err) => Err(err),
        };

        match result {
            Ok(()) => self.send_toast(Toast::success(format!(
                "Layers successfully exported to {name}."
            ))),
            Err(err) => self.send_toast(Toast::error(format!(
                "Layers failed to export to {name}. Reason: {err}."
            ))),
        }
    }
}
