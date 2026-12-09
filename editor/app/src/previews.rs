//! Material thumbnails (`material_previews`, D-031): a material document's layer stack baked
//! by the cooker's CPU evaluator (`fe_cook::material_previews`, the bake's own resolving and
//! reading) on a worker thread, so the UI thread never waits for textures to decode. One bake
//! runs per document at a time; a newer ask waits for it and replaces any older waiting one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use base64::Engine as _;
use fe_editor_ipc::{LayerPreviews, PreviewAsk, StackPreviews};
use fe_editor_model::DocId;

/// What a bake needs: the ask and the document as it stood when asked.
#[derive(Debug, Clone)]
pub(crate) struct Job {
    pub ask: PreviewAsk,
    pub file: PathBuf,
    pub value: serde_json::Value,
}

type Done = (PreviewAsk, Result<StackPreviews, String>);

/// The thumbnail bakes of one editor session.
pub(crate) struct Previews {
    /// The folder holding `Content` (a copy of the project's in automated runs).
    project: PathBuf,
    engine: Option<PathBuf>,
    running: HashMap<DocId, ()>,
    waiting: HashMap<DocId, Job>,
    send: mpsc::Sender<Done>,
    receive: mpsc::Receiver<Done>,
}

impl Previews {
    pub(crate) fn new(project: &Path, engine: Option<&Path>) -> Previews {
        let (send, receive) = mpsc::channel();
        Previews {
            project: project.to_path_buf(),
            engine: engine.map(Path::to_path_buf),
            running: HashMap::new(),
            waiting: HashMap::new(),
            send,
            receive,
        }
    }

    /// Bakes `job` now, or after the bake running for its document.
    pub(crate) fn ask(&mut self, job: Job) {
        if self.running.contains_key(&job.ask.doc) {
            self.waiting.insert(job.ask.doc, job);
        } else {
            self.start(job);
        }
    }

    /// The bakes finished since the last call; starts what waited for them.
    pub(crate) fn poll(&mut self) -> Vec<Done> {
        let done: Vec<Done> = self.receive.try_iter().collect();
        for (ask, _) in &done {
            self.running.remove(&ask.doc);
            if let Some(job) = self.waiting.remove(&ask.doc) {
                self.start(job);
            }
        }
        done
    }

    fn start(&mut self, job: Job) {
        self.running.insert(job.ask.doc, ());
        let (project, engine, send) =
            (self.project.clone(), self.engine.clone(), self.send.clone());
        std::thread::spawn(move || {
            let result = bake(&project, engine.as_deref(), &job);
            // The session may have ended: nobody to tell.
            let _ = send.send((job.ask, result));
        });
    }
}

/// `job`'s thumbnails as PNG data URLs, or the stack's error.
pub(crate) fn bake(
    project: &Path,
    engine: Option<&Path>,
    job: &Job,
) -> Result<StackPreviews, String> {
    let p = fe_cook::material_previews(project, engine, &job.file, &job.value, job.ask.size)
        .map_err(|e| e.to_string())?;
    Ok(StackPreviews {
        base: data_url(&p.base),
        layers: p
            .layers
            .iter()
            .map(|l| LayerPreviews {
                source: data_url(&l.source),
                mask: data_url(&l.mask),
                after: data_url(&l.after),
            })
            .collect(),
    })
}

/// `image` (linear RGB; the mask's grey is shown as is) as an sRGB PNG data URL.
fn data_url(image: &fe_material::Image) -> String {
    let rgb: Vec<u8> = image
        .texels
        .iter()
        .flat_map(|t| [t[0], t[1], t[2]])
        .map(|v| (linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8)
        .collect();
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, image.width, image.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header to memory");
        writer.write_image_data(&rgb).expect("PNG data to memory");
    }
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    )
}

fn linear_to_srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(url: &str) -> (u32, u32, Vec<u8>) {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(
                url.strip_prefix("data:image/png;base64,")
                    .expect("a PNG data URL"),
            )
            .expect("base64");
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .expect("PNG");
        let mut buf = vec![0; reader.output_buffer_size().expect("size")];
        let info = reader.next_frame(&mut buf).expect("frame");
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    #[test]
    fn thumbnails_are_srgb_pngs_of_the_linear_colour() {
        let image = fe_material::Image::filled(3, 2, [0.2159, 1.0, 0.0, 1.0]);
        let (w, h, rgb) = decode(&data_url(&image));
        assert_eq!((w, h), (3, 2));
        // Linear 0.2159 is sRGB 128.
        assert_eq!(&rgb[..3], &[128, 255, 0]);
        assert_eq!(rgb.len(), 3 * 2 * 3);
    }

    #[test]
    fn a_documents_bakes_run_one_at_a_time_and_the_latest_waiting_ask_wins() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("Content")).expect("content");
        let mut previews = Previews::new(dir.path(), None);
        let doc = DocId(7);
        let job = |key| Job {
            ask: PreviewAsk { doc, key, size: 4 },
            file: dir.path().join("Content/M.fmat"),
            value: serde_json::json!({
                "format": "fe.material", "schema_version": 1,
                "guid": "6f0c2b8e-3a5d-4e1f-9b7c-2d4e6f8a0b1c", "name": "M",
                "base_color": [0.5, 0.5, 0.5, 1.0], "metallic": 0.0, "roughness": 0.5,
                "emissive": [0.0, 0.0, 0.0], "alpha_mode": "opaque", "alpha_cutoff": 0.5,
                "double_sided": false, "textures": {},
                "layers": [{ "name": "Red", "source": { "type": "fill", "base_color": [1.0, 0.0, 0.0, 1.0], "metallic": 0.0, "roughness": 0.5 } }],
            }),
        };
        previews.ask(job(1));
        previews.ask(job(2));
        previews.ask(job(3));
        let mut keys = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while keys.len() < 2 && std::time::Instant::now() < deadline {
            for (ask, result) in previews.poll() {
                let p = result.expect("a stack bakes");
                assert_eq!(p.layers.len(), 1);
                let (_, _, rgb) = decode(&p.layers[0].after);
                assert_eq!(&rgb[..3], &[255, 0, 0], "the fill covers the base");
                keys.push(ask.key);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // The first ran; the second was replaced by the third while it waited.
        assert_eq!(keys, [1, 3]);
    }
}
