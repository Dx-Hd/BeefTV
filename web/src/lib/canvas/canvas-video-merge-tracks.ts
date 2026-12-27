import type { FFmpegInstance } from "./canvas-ffmpeg-session";

type Stream = {
    index?: number;
    codec_type: string;
    codec_name?: string;
    width?: number;
    height?: number;
    pix_fmt?: string;
    time_base?: string;
    sample_rate?: string;
    channels?: number;
    duration?: string;
    nb_frames?: string;
    disposition?: { attached_pic?: number };
};

type Clip = { file: string; video: Stream; audio?: Stream; seconds: number };

// The packaged ffprobe can return -1 after successfully writing the JSON file.
// A distinct, freshly removed report prevents accepting another clip's metadata.
export async function probeClip(ffmpeg: FFmpegInstance, file: string, signal?: AbortSignal): Promise<Clip> {
    signal?.throwIfAborted();
    const report = file.split("/").at(-1) + ".json";
    const failure = () => new Error("无法确认合并素材的视频轨道或时长，请检查视频是否完整");
    try {
        const code = await ffmpeg.ffprobe(["-v", "error", "-show_entries",
            "stream=index,codec_type,codec_name,width,height,pix_fmt,time_base,sample_rate,channels,duration,nb_frames:stream_disposition=attached_pic:format=duration",
            "-of", "json", file, "-o", report]);
        if (code !== 0 && code !== -1) throw failure();
        const data = await ffmpeg.readFile(report);
        const info = JSON.parse(typeof data === "string" ? data : new TextDecoder().decode(data)) as { streams?: Stream[]; format?: { duration?: string } };
        const video = info.streams?.find(s => s.codec_type === "video" && !s.disposition?.attached_pic);
        const audio = info.streams?.find(s => s.codec_type === "audio");
        // concat 的默认切点是容器末尾。长音轨会把后一个镜头推迟，必须优先按画面计时。
        const seconds = Number(video?.duration) || Number(info.format?.duration);
        if (!video?.width || !video.height || !Number.isFinite(seconds) || seconds <= 0) throw failure();
        return { file, video, audio, seconds };
    } finally {
        if (!signal?.aborted) await ffmpeg.deleteFile(report).catch(() => undefined);
    }
}

// Keep the video bitstream when only the time base differs. Resizing here must
// never crop or downscale a shot, even if a neighbouring clip is smaller.
export async function prepareClipTracks(ffmpeg: FFmpegInstance, clips: Clip[], prefix: string, temporary: string[], signal?: AbortSignal) {
    const first = clips[0]!.video;
    const convertVideo = clips.some(({ video: v }) => v.codec_name !== first.codec_name || v.width !== first.width || v.height !== first.height || v.pix_fmt !== first.pix_fmt);
    const alignClock = convertVideo || clips.some(c => c.video.time_base !== first.time_base || c.video.index !== first.index);
    const width = 2 * Math.ceil(Math.max(...clips.map(c => c.video.width!)) / 2);
    const height = 2 * Math.ceil(Math.max(...clips.map(c => c.video.height!)) / 2);
    const files: string[] = [];
    for (const [index, clip] of clips.entries()) {
        signal?.throwIfAborted();
        if (!alignClock) {
            files.push(clip.file);
            continue;
        }
        const file = prefix + "track-" + index + ".mp4";
        temporary.push(file);
        const args = ["-i", clip.file, "-map", "0:V:0", "-an", "-video_track_timescale", "90000"];
        if (convertVideo) args.push("-vf", `pad=${width}:${height}:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p`, "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-vsync", "0");
        else args.push("-c:v", "copy");
        if (await ffmpeg.exec([...args, file]) !== 0) throw new Error(`第 ${index + 1} 个视频的画面无法对齐`);
        files.push(file);
    }
    return { files, audio: audioPlan(clips, alignClock) };
}

// The concat demuxer follows the first clip's stream layout. When audio needs
// alignment, trim on a single sample clock and encode once: encoding silence per
// shot adds an AAC priming delay at every cut and accumulates seconds of drift.
function audioPlan(clips: Clip[], separate: boolean) {
    const audio = clips.flatMap(c => c.audio ? [c.audio] : []);
    const first = audio[0];
    if (!first) return [];
    const rate = Math.max(...audio.map(a => Number(a.sample_rate) || 48000));
    const channels = Math.max(...audio.map(a => a.channels || 2));
    const compatible = audio.length === clips.length && audio.every(a => a.codec_name === first.codec_name && Number(a.sample_rate) === rate && a.channels === channels);
    if (!separate && compatible && clips.every(c =>
        Math.abs(Number(c.audio?.duration) - c.seconds) < 1 / rate &&
        (clips.length === 1 || first.codec_name !== "aac" || Number(c.audio?.nb_frames) * 1024 === Math.round(c.seconds * rate))
    )) return [];
    const args: string[] = [];
    const filters: string[] = [];
    let time = 0, cursor = 0, stream = 0;
    for (const [index, clip] of clips.entries()) {
        time += clip.seconds;
        const end = Math.round(time * rate);
        const samples = end - cursor;
        cursor = end;
        if (clip.audio) args.push("-vn", "-i", clip.file);
        const source = clip.audio
            ? `[${++stream}:a:0]aresample=${rate}:first_pts=0,apad=whole_len=${samples}`
            : `anullsrc=r=${rate}:cl=${channels}c`;
        filters.push(`${source},atrim=end_sample=${samples},asetpts=N/SR/TB[s${index}]`);
    }
    filters.push(clips.map((_, i) => `[s${i}]`).join("") + `concat=n=${clips.length}:v=0:a=1[track]`);
    return [...args, "-filter_complex", filters.join(";"), "-map", "0:V:0", "-map", "[track]", "-c:a", "aac", "-b:a", "192k", "-ar", String(rate), "-ac", String(channels)];
}

export function verifyMergedTracks(clips: Clip[], output: Clip) {
    const expectedFrames = clips.map(c => Number(c.video.nb_frames));
    const expectedSeconds = clips.reduce((n, c) => n + c.seconds, 0);
    const frames = Number(output.video.nb_frames);
    const lostFrames = expectedFrames.every(n => n > 0) && frames > 0
        && frames < expectedFrames.reduce((total, n) => total + n, 0);
    if (lostFrames || Math.abs(output.seconds - expectedSeconds) > 0.08) throw new Error("合并后的画面不完整或时长异常，未创建成片");
    if (clips.some(c => c.audio)) {
        if (!output.audio) throw new Error("合并后的音轨丢失，未创建成片");
        const seconds = Number(output.audio.duration);
        if (!Number.isFinite(seconds) || Math.abs(seconds - expectedSeconds) > 0.08) throw new Error("合并后的音轨时长异常，未创建成片");
    }
}
