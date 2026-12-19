//! Vidéo encodée par ffmpeg au fil du rendu : les images lui parviennent par un tube, en pixels
//! bruts, sans jamais être écrites sur le disque.

use std::{
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
};

use anyhow::{Context, Result, bail};
use resvg::tiny_skia::Pixmap;

const FFMPEG: &str = "ffmpeg";

/// Vérifie que ffmpeg peut être lancé.
pub fn check_ffmpeg() -> Result<()> {
    let output = Command::new(FFMPEG)
        .arg("-version")
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("{FFMPEG} introuvable : installez-le ou retirez --timelapse"))?;
    if !output.status.success() {
        bail!("`{FFMPEG} -version` a échoué ({})", output.status);
    }
    Ok(())
}

/// Vidéo en cours d'encodage. Toutes ses images ont la taille de la première.
pub struct Video {
    path: PathBuf,
    size: (u32, u32),
    child: Child,
    stdin: Option<ChildStdin>,
    frames: usize,
}

impl Video {
    /// Lance ffmpeg pour écrire `path` (remplacé s'il existe) à `fps` images par seconde.
    pub fn start(path: &Path, size: (u32, u32), fps: u32) -> Result<Self> {
        let (width, height) = size;
        let mut child = Command::new(FFMPEG)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "rawvideo", "-pix_fmt", "rgba"])
            .args(["-video_size", &format!("{width}x{height}")])
            .args(["-framerate", &fps.to_string()])
            .args(["-i", "pipe:0"])
            // H.264 en yuv420p exige des dimensions paires : compléter d'une ligne blanche
            .args(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2:color=white"])
            .args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("lancement de {FFMPEG}"))?;
        let stdin = child.stdin.take();
        Ok(Self {
            path: path.to_path_buf(),
            size,
            child,
            stdin,
            frames: 0,
        })
    }

    /// Ajoute une image à la vidéo.
    pub fn push(&mut self, frame: &Pixmap) -> Result<()> {
        if (frame.width(), frame.height()) != self.size {
            bail!(
                "image de {}x{} pour une vidéo de {}x{}",
                frame.width(),
                frame.height(),
                self.size.0,
                self.size.1
            );
        }
        let stdin = self.stdin.as_mut().context("vidéo déjà terminée")?;
        match stdin.write_all(frame.data()) {
            Ok(()) => {
                self.frames += 1;
                Ok(())
            }
            // ffmpeg s'est arrêté : son message d'erreur est rendu par `finish`
            Err(err) if err.kind() == ErrorKind::BrokenPipe => self.fail(),
            Err(err) => Err(err).context("envoi d'une image à ffmpeg"),
        }
    }

    /// Termine l'encodage ; renvoie le nombre d'images de la vidéo.
    pub fn finish(mut self) -> Result<usize> {
        drop(self.stdin.take());
        let frames = self.frames;
        self.wait()?;
        Ok(frames)
    }

    fn fail(&mut self) -> Result<()> {
        drop(self.stdin.take());
        self.wait()?;
        bail!("ffmpeg s'est arrêté avant la fin de la vidéo")
    }

    fn wait(&mut self) -> Result<()> {
        let output = self.child_output()?;
        if !output.status.success() {
            std::fs::remove_file(&self.path).ok();
            bail!(
                "ffmpeg a échoué ({}) en écrivant {} : {}",
                output.status,
                self.path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(())
    }

    fn child_output(&mut self) -> Result<std::process::Output> {
        let mut stderr = Vec::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            std::io::Read::read_to_end(&mut pipe, &mut stderr).ok();
        }
        let status = self.child.wait().context("attente de ffmpeg")?;
        Ok(std::process::Output {
            status,
            stdout: Vec::new(),
            stderr,
        })
    }
}

impl Drop for Video {
    /// Une vidéo abandonnée (erreur pendant le rendu) n'est pas gardée à moitié écrite.
    fn drop(&mut self) {
        if self.stdin.take().is_some() {
            self.child.kill().ok();
            self.child.wait().ok();
            std::fs::remove_file(&self.path).ok();
        }
    }
}
