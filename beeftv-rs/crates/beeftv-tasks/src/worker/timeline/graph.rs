//! 只把服务器生成的计划降为滤镜图。文件名由本次渲染分配，用户文本只进字幕文件。
use super::{Check, Clip, Media, Plan, fail};
use beeftv_media::{ffmpeg::resolve_ffmpeg, probe::VIDEO_CONTAINERS};
use std::{collections::BTreeMap, path::Path, process::Stdio};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

fn seconds(ms: i64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

struct Graph<'a> {
    files: &'a BTreeMap<String, Media>,
    input: Vec<String>,
    filters: Vec<String>,
    inputs: usize,
    mix: String,
    audio_count: usize,
    plan: &'a Plan,
}

impl<'a> Graph<'a> {
    fn new(plan: &'a Plan, files: &'a BTreeMap<String, Media>) -> Self {
        let base = format!(
            "anullsrc=r={}:cl=stereo:d={}[base]",
            plan.output.sample_rate,
            seconds(plan.duration_ms)
        );
        Self {
            files,
            plan,
            input: Vec::new(),
            filters: vec![base],
            inputs: 0,
            mix: "[base]".into(),
            audio_count: 0,
        }
    }

    fn add_input(&mut self, clip: &Clip) -> Check<(usize, bool)> {
        let media = self
            .files
            .get(&clip.source_id)
            .ok_or_else(|| fail("时间线缺少素材"))?;
        let image = clip.kind == "image";
        let meta = &media.facts;
        if clip.kind == "video" && !meta.has_video {
            return Err(fail("视频缺少可用画面"));
        }
        if clip.kind == "audio" && !meta.has_audio {
            return Err(fail("独立音频素材没有可用音轨"));
        }
        if !image
            && (meta.duration_ms <= 0
                || clip.source_start_ms + clip.duration_ms > meta.duration_ms + 100)
        {
            return Err(fail("素材时长不足，请调整裁剪范围"));
        }
        let index = self.inputs;
        self.inputs += 1;
        self.input.extend([
            "-protocol_whitelist".into(),
            "file".into(),
            "-threads".into(),
            "1".into(),
        ]);
        if image {
            self.input.extend([
                "-f".into(),
                "image2".into(),
                "-pattern_type".into(),
                "none".into(),
                "-loop".into(),
                "1".into(),
                "-framerate".into(),
                self.plan.output.fps.to_string(),
            ]);
        } else {
            if let Some(format) = media.demuxer {
                self.input.extend(["-f".into(), format.into()]);
            } else {
                self.input
                    .extend(["-format_whitelist".into(), VIDEO_CONTAINERS.into()]);
            }
            self.input
                .extend(["-ss".into(), seconds(clip.source_start_ms)]);
        }
        self.input.extend([
            "-t".into(),
            seconds(clip.duration_ms),
            "-i".into(),
            media.name.clone(),
        ]);
        Ok((index, meta.has_audio))
    }

    fn mix_clip(&mut self, index: usize, clip: &Clip) {
        if clip.muted {
            return;
        }
        let mut fades = String::new();
        let start = clip.fade_in_ms.min(clip.duration_ms);
        if start > 0 {
            fades.push_str(&format!(",afade=t=in:st=0:d={}", seconds(start)));
        }
        let end = clip.fade_out_ms.min(clip.duration_ms);
        if end > 0 {
            fades.push_str(&format!(
                ",afade=t=out:st={}:d={}",
                seconds(clip.duration_ms - end),
                seconds(end)
            ));
        }
        let label = format!("[a{}]", self.audio_count);
        // adelay 会为整个偏移保留每个声道的采样缓冲。按需产生静音，长项目无需同时缓存所有前缀。
        let sound = format!("[clip{index}]");
        self.filters.push(format!(
            "[{index}:a:0]aformat=sample_fmts=fltp:sample_rates={}:channel_layouts=stereo,asetpts=PTS-STARTPTS,volume={:.6},apad,atrim=duration={}{fades},asetpts=PTS-STARTPTS{}",
            self.plan.output.sample_rate,clip.volume,seconds(clip.duration_ms),if clip.start_ms>0{&sound}else{&label}
        ));
        if clip.start_ms > 0 {
            self.filters.push(format!("anullsrc=r={}:cl=stereo:d={},aformat=sample_fmts=fltp[wait{index}];[wait{index}]{sound}concat=n=2:v=0:a=1{label}",
                self.plan.output.sample_rate,seconds(clip.start_ms)));
        }
        self.audio_count += 1;
        self.mix.push_str(&label);
    }

    fn build(mut self) -> Check<(Vec<String>, String)> {
        let plan = self.plan;
        let o = &plan.output;
        let (w, h, fps) = (o.width, o.height, o.fps);
        let mut sequence = String::new();
        for (i, clip) in plan.segments.iter().enumerate() {
            let span = seconds(clip.duration_ms);
            let visual = if clip.kind == "gap" {
                format!("color=c=black:s={w}x{h}:r={fps}:d={span}")
            } else {
                let (input, has_audio) = self.add_input(clip)?;
                if clip.kind == "video" && has_audio {
                    self.mix_clip(input, clip);
                }
                format!(
                    "[{input}:v:0]setpts=PTS-STARTPTS,scale={w}:{h}:force_original_aspect_ratio=decrease:force_divisible_by=2,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2"
                )
            };
            // 按绝对边界换算帧数，避免逐段四舍五入后画面和独立音轨逐渐错位。
            let boundary = |ms: i64| (ms * fps + 999) / 1000;
            let frames =
                (boundary(clip.start_ms + clip.duration_ms) - boundary(clip.start_ms)).max(1);
            self.filters.push(format!("{visual},setsar=1,format=yuv420p,tpad=stop_mode=clone:stop_duration={span},fps={fps},trim=end_frame={frames},setpts=PTS-STARTPTS[v{i}]"));
            sequence.push_str(&format!("[v{i}]"));
        }
        self.filters.push(format!(
            "{sequence}concat=n={}:v=1:a=0[vbase]",
            self.plan.segments.len()
        ));
        for clip in &plan.audio {
            let (index, _) = self.add_input(clip)?;
            self.mix_clip(index, clip);
        }
        self.filters.push(format!(
            "{}amix=inputs={}:duration=first:normalize=0,atrim=duration={}[aout]",
            self.mix,
            self.audio_count + 1,
            seconds(self.plan.duration_ms)
        ));
        if self.plan.subtitle_srt.is_empty() {
            self.filters.push("[vbase]null[vout]".into());
        } else {
            let size = (h as f64 / 24.).min(w as f64 / 18.);
            let font = (size * 4. / 3.).round().max(1.);
            let x = (w as f64 * 0.08).round().max(1.);
            let y = (h as f64 * 0.07).round().max(1.);
            let outline = (size / 24.).max(1.);
            self.filters.push(format!("[vbase]subtitles=filename=timeline.srt:force_style='PlayResX={w},PlayResY={h},FontSize={font},MarginL={x},MarginR={x},MarginV={y},Outline={outline:.2},Shadow=0,Alignment=2,WrapStyle=0'[vout]"));
        }
        Ok((self.input, self.filters.join(";")))
    }
}

async fn check_fonts(mut stderr: impl AsyncRead + Unpin) -> Check<bool> {
    let mut data = vec![0; 8192 + 256];
    let mut carry = 0;
    let mut missing = false;
    loop {
        let n = stderr
            .read(&mut data[carry..])
            .await
            .map_err(|_| fail("无法读取渲染诊断"))?;
        if n == 0 {
            break;
        }
        let total = carry + n;
        let log = String::from_utf8_lossy(&data[..total]).to_ascii_lowercase();
        missing |= [
            "failed to find any fallback",
            "no usable fontconfig",
            "fontselect: failed",
            "can't find selected font provider",
            "couldn't find font family",
            "failed to find font",
            "no fonts found",
            "missing glyph",
        ]
        .iter()
        .any(|term| log.contains(term));
        carry = total.min(256);
        data.copy_within(total - carry..total, 0);
    }
    Ok(missing)
}

pub(super) async fn render(plan: &Plan, files: &BTreeMap<String, Media>, dir: &Path) -> Check<()> {
    let (args, graph) = Graph::new(plan, files).build()?;
    if !plan.subtitle_srt.is_empty() {
        fs::write(dir.join("timeline.srt"), plan.subtitle_srt.as_bytes())
            .await
            .map_err(|_| fail("无法写入渲染字幕"))?;
    }
    let mut cmd = Command::new(resolve_ffmpeg().map_err(|_| fail("服务端未安装 FFmpeg"))?);
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .args([
            "-hide_banner",
            "-nostdin",
            "-n",
            "-xerror",
            "-loglevel",
            "warning",
            "-filter_complex_threads",
            "1",
            "-filter_threads",
            "1",
        ])
        .args(args)
        .args([
            "-filter_complex",
            &graph,
            "-map",
            "[vout]",
            "-map",
            "[aout]",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "23",
            "-threads",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-r",
            &plan.output.fps.to_string(),
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
            "-shortest",
            "-t",
            &seconds(plan.duration_ms),
            "-f",
            "mp4",
            "render.mp4",
        ]);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut child = cmd.spawn().map_err(|_| fail("无法启动 FFmpeg 渲染"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| fail("无法读取渲染诊断"))?;
    let (missing, status) = tokio::join!(check_fonts(stderr), child.wait());
    if !plan.subtitle_srt.is_empty() && missing? {
        return Err(fail("字幕渲染缺少可用字体"));
    }
    if !status.is_ok_and(|s| s.success()) {
        return Err(fail("FFmpeg 无法渲染时间线，请检查媒体及字幕支持"));
    }
    Ok(())
}
