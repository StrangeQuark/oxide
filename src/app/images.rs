use super::{
    Attachment, Conversation, Dialog, Ide, SentImage, StoredImage, Task, config, egui, history,
    label,
};
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageFormat, RgbaImage, imageops::FilterType};
use std::{io::Cursor, path::Path, sync::Arc};

const LIMIT: usize = 2 * 1024 * 1024;
const MAX_IMAGE_SIDE: u32 = 4096;
pub struct Prepared(pub Attachment, pub egui::ColorImage);

fn preview(image: &DynamicImage, width: u32, height: u32) -> egui::ColorImage {
    let small = if image.width() > width || image.height() > height {
        image.thumbnail(width, height).into_rgba8()
    } else {
        image.to_rgba8()
    };
    egui::ColorImage::from_rgba_unmultiplied(
        [small.width() as usize, small.height() as usize],
        &small,
    )
}

fn load_preview_texture(ctx: &egui::Context, image: &DynamicImage) -> egui::TextureHandle {
    let limit = ctx
        .input(|input| input.max_texture_side)
        .clamp(1, MAX_IMAGE_SIDE as usize) as u32;
    ctx.load_texture(
        "image-preview",
        preview(image, limit, limit),
        egui::TextureOptions::LINEAR,
    )
}

fn from_file(path: &Path) -> Result<Prepared> {
    let bytes = config::read_bytes(path, LIMIT)?;
    let format = image::guess_format(&bytes)?;
    let mime = match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        _ => anyhow::bail!("Select a PNG or JPEG image"),
    };
    let image = decode(&bytes, format)?;
    Ok(Prepared(
        Attachment::Image {
            label: label(path),
            mime: mime.into(),
            data: bytes,
        },
        preview(&image, 320, 200),
    ))
}

fn decode(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

fn pasted(source: &egui::ColorImage) -> Result<Prepared> {
    let [w, h] = source.resolution();
    ensure!(
        w > 0 && h > 0 && w.saturating_mul(h) <= 40_000_000 && w * h == source.pixels().len(),
        "Clipboard image must contain 1 to 40,000,000 pixels"
    );
    let rgba = source
        .pixels()
        .iter()
        .flat_map(|p| p.to_srgba_unmultiplied())
        .collect();
    let mut image = DynamicImage::ImageRgba8(
        RgbaImage::from_raw(w as u32, h as u32, rgba).context("Invalid clipboard image")?,
    );
    if w.max(h) > MAX_IMAGE_SIDE as usize {
        image = image.resize(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE, FilterType::Triangle);
    }
    let mut data = Vec::new();
    image.write_to(&mut Cursor::new(&mut data), ImageFormat::Png)?;
    let mut mime = "image/png";
    if data.len() > LIMIT {
        // Flatten transparency on white before converting large photos to JPEG.
        let mut rgb = image.into_rgba8();
        for p in rgb.pixels_mut() {
            let alpha = u32::from(p[3]);
            for channel in &mut p.0[..3] {
                *channel = ((u32::from(*channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
            }
            p[3] = 255;
        }
        image = DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(rgb).into_rgb8());
        mime = "image/jpeg";
        loop {
            data.clear();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 90)
                .encode_image(&image)?;
            if data.len() <= LIMIT {
                break;
            }
            image = image.resize(
                (image.width() * 3 / 4).max(1),
                (image.height() * 3 / 4).max(1),
                FilterType::Triangle,
            );
        }
    }
    let label = if mime == "image/png" {
        "Clipboard.png"
    } else {
        "Clipboard.jpg"
    };
    Ok(Prepared(
        Attachment::Image {
            label: label.into(),
            mime: mime.into(),
            data,
        },
        preview(&image, 320, 200),
    ))
}

fn decode_sent_image(state: &Path, image: &StoredImage) -> Result<DynamicImage> {
    let bytes;
    let data = if image.data.is_empty() {
        let path = history::image_path(state, &image.id).context("Invalid chat image reference")?;
        bytes = config::read_bytes(&path, LIMIT)?;
        bytes.as_slice()
    } else {
        &image.data
    };
    decode(data, image::guess_format(data)?)
}

impl Ide {
    pub(super) fn restore_chat_images(&self, conversation: &mut Conversation) {
        for message in &conversation.transcript.messages {
            for image in &message.images {
                if let Ok(decoded) = decode_sent_image(&self.locations.state, image) {
                    let thumbnail = self.ctx.load_texture(
                        "chat-image",
                        preview(&decoded, 320, 200),
                        egui::TextureOptions::LINEAR,
                    );
                    conversation
                        .transcript
                        .images
                        .entry(message.turn)
                        .or_default()
                        .push(SentImage {
                            stored: image.clone(),
                            thumbnail,
                        });
                }
            }
        }
    }

    pub(crate) fn preview_draft_image(&mut self, key: Option<u64>, index: usize) -> Result<()> {
        let draft = self.draft_mut(key)?;
        let Some(Attachment::Image { label, data, .. }) = draft.attachments.get(index) else {
            return Ok(());
        };
        let label = label.clone();
        let decoded = decode(data, image::guess_format(data)?)?;
        self.show_image_preview(label, decoded);
        Ok(())
    }

    pub(crate) fn preview_sent_image(&mut self, image: SentImage) {
        match decode_sent_image(&self.locations.state, &image.stored) {
            Ok(decoded) => self.show_image_preview(image.stored.label, decoded),
            Err(error) => self.fail(error.to_string()),
        }
    }

    fn show_image_preview(&mut self, label: String, decoded: DynamicImage) {
        let texture = load_preview_texture(&self.ctx, &decoded);
        self.show_dialog(Dialog::ImagePreview {
            label,
            texture,
            zoom: 1.0,
        });
    }

    pub(crate) fn choose_image(&mut self, key: Option<u64>) {
        self.queue_image(key, None);
    }

    pub(crate) fn queue_image(&mut self, key: Option<u64>, source: Option<Arc<egui::ColorImage>>) {
        let serial = self.sequence();
        let Ok(draft) = self.draft_mut(key) else {
            return;
        };
        if draft.attachments.len() + draft.pending_images >= 5 {
            self.fail("Attach up to five items per prompt");
            return;
        }
        draft.pending_images += 1;
        self.job(
            async move {
                let job = if let Some(image) = source {
                    tokio::task::spawn_blocking(move || pasted(&image))
                } else {
                    let Some(file) = rfd::AsyncFileDialog::new()
                        .set_title("Attach image")
                        .add_filter("PNG or JPEG", &["png", "jpg", "jpeg"])
                        .pick_file()
                        .await
                    else {
                        return Task::Image(key, serial, Ok(None));
                    };
                    tokio::task::spawn_blocking(move || from_file(file.path()))
                };
                Task::Image(
                    key,
                    serial,
                    job.await.map_err(Into::into).and_then(|r| r.map(Some)),
                )
            },
            false,
        );
    }

    pub(super) fn finish_image(
        &mut self,
        key: Option<u64>,
        serial: u64,
        result: Result<Option<Prepared>>,
    ) -> Result<()> {
        let ctx = self.ctx.clone();
        let Ok(draft) = self.draft_mut(key) else {
            return Ok(());
        };
        draft.pending_images = draft.pending_images.saturating_sub(1);
        if let Some(Prepared(attachment, thumbnail)) = result? {
            // Images precede text attachments. Encoding jobs can finish out of order.
            let index = draft.previews.partition_point(|(id, _)| *id < serial);
            draft.attachments.insert(index, attachment);
            draft.previews.insert(
                index,
                (
                    serial,
                    ctx.load_texture("chat-image", thumbnail, egui::TextureOptions::LINEAR),
                ),
            );
        }
        Ok(())
    }
}

#[test]
fn clipboard_pixels_survive_attachment_encoding() {
    let source = egui::ColorImage::from_rgba_unmultiplied([2, 1], &[255, 0, 0, 255, 0, 0, 0, 0]);
    let Prepared(Attachment::Image { data, mime, .. }, _) = pasted(&source).unwrap() else {
        panic!()
    };
    assert_eq!(mime, "image/png");
    assert_eq!(
        image::load_from_memory(&data)
            .unwrap()
            .into_rgba8()
            .as_raw(),
        &[255, 0, 0, 255, 0, 0, 0, 0]
    );
}

#[test]
fn preview_preserves_screenshot_resolution_within_texture_limit() {
    let ctx = egui::Context::default();
    let image = DynamicImage::new_rgba8(2560, 1349);

    for (limit, expected_size) in [(4096, [2560, 1349]), (2048, [2048, 1079])] {
        let mut output = ctx.run_ui(
            egui::RawInput {
                max_texture_side: Some(limit),
                ..Default::default()
            },
            |_| {
                let texture = load_preview_texture(&ctx, &image);
                assert_eq!(texture.resolution(), expected_size);
            },
        );
        output.textures_delta.clear();
    }
}
