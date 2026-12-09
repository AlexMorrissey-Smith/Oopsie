//! Thumbnails: decoded on a background thread, uploaded to the GPU a few per frame.

use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use std::collections::HashMap;
use std::path::PathBuf;

/// Uploads per frame, so scrolling stays smooth.
const PER_FRAME: usize = 24;

/// The thumbnail cache.
pub struct Thumbs {
    tx: Sender<(u64, PathBuf)>,
    rx: Receiver<(u64, ColorImage)>,
    textures: HashMap<u64, TextureHandle>,
    asked: std::collections::HashSet<u64>,
    generation: u64,
}

impl Default for Thumbs {
    fn default() -> Self {
        Self::new()
    }
}

impl Thumbs {
    /// Starts the decoder thread.
    pub fn new() -> Self {
        let (tx, jobs) = unbounded::<(u64, PathBuf)>();
        let (done, rx) = unbounded();
        std::thread::Builder::new()
            .name("oopsie-thumbs".into())
            .spawn(move || {
                for (id, path) in jobs {
                    if let Some(img) = decode(&path) {
                        let _ = done.send((id, img));
                    }
                }
            })
            .ok();
        Self {
            tx,
            rx,
            textures: HashMap::new(),
            asked: Default::default(),
            generation: 0,
        }
    }

    /// Asks for a thumbnail to be loaded.
    pub fn want(&mut self, id: u64, path: PathBuf) {
        if self.asked.insert(id) {
            let _ = self.tx.send((id, path));
        }
    }

    /// Uploads a few decoded thumbnails. Call once a frame.
    pub fn upload(&mut self, ctx: &egui::Context) -> bool {
        let mut any = false;
        for _ in 0..PER_FRAME {
            match self.rx.try_recv() {
                Ok((id, img)) => {
                    if self.asked.contains(&id) {
                        let name = format!("thumb-{}-{id}", self.generation);
                        self.textures
                            .insert(id, ctx.load_texture(name, img, TextureOptions::LINEAR));
                        any = true;
                    }
                }
                Err(_) => break,
            }
        }
        any
    }

    /// The texture for a file, if loaded.
    pub fn get(&self, id: u64) -> Option<&TextureHandle> {
        self.textures.get(&id)
    }

    /// Forgets every thumbnail (a new scan).
    pub fn clear(&mut self) {
        self.textures.clear();
        self.asked.clear();
        self.generation += 1;
        while self.rx.try_recv().is_ok() {}
    }
}

fn decode(path: &std::path::Path) -> Option<ColorImage> {
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}
