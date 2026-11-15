//! 裁切任务的端到端验证。
//!
//! 需要本机有 ffmpeg，默认忽略：CI 里没有它，而这两条测试本身也只是在验证
//! 「参数拼对了、进度回来了」——纯逻辑部分在 `src/clip/export.rs` 的单测里。

use futures::StreamExt as _;
use ngy_video_player::clip::{
    BatchEvent, BatchJob, BatchOutcome, ClipEvent, ClipJob, ClipOutcome, ClipRange, ClipRequest,
    ConcatEvent, ConcatJob, ConcatOutcome, ConcatRequest, CutKind, ExportMode, ExportOptions,
    OutputFormat, plan_batch,
};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 生成一段 4 秒、每秒一个关键帧的测试视频。关键帧间隔固定下来，
/// 无损流复制的起点才有确定的落点。
fn sample(ffmpeg: &Path, dir: &Path) -> PathBuf {
    let input = dir.join("in.mp4");
    let generated = Command::new(ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=25:duration=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-pix_fmt",
            "yuv420p",
            // 带上色彩标签：zscale 靠它判断输入色彩空间，无标签的源上滤镜链
            // 会直接报「no path between colorspaces」。真实片源都有这些标签。
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-c:a",
            "aac",
        ])
        .arg(&input)
        .status()
        .expect("生成测试视频失败");
    assert!(generated.success());
    input
}

fn run(request: ClipRequest) -> (ClipOutcome, Vec<f32>) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let _job = ClipJob::start(request, tx).expect("启动裁切失败");
    futures::executor::block_on(async {
        let mut progress = Vec::new();
        while let Some(event) = rx.next().await {
            match event {
                ClipEvent::Progress(value) => progress.push(value),
                ClipEvent::Done(outcome) => return (outcome, progress),
            }
        }
        panic!("任务没有回报结果");
    })
}

fn assert_output(output: &Path) {
    assert!(output.is_file(), "输出文件不存在");
    assert!(std::fs::metadata(output).unwrap().len() > 0);
}

/// 生成一段带一条 srt 字幕轨的视频，用来验证烧录。
fn sample_with_subtitle(ffmpeg: &Path, dir: &Path) -> PathBuf {
    let subtitle = dir.join("sub.srt");
    std::fs::write(
        &subtitle,
        "1\n00:00:00,500 --> 00:00:02,000\n你好\n\n2\n00:00:02,000 --> 00:00:03,500\n世界\n",
    )
    .unwrap();
    let input = dir.join("in-sub.mkv");
    let status = Command::new(ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=25:duration=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
        ])
        .arg("-i")
        .arg(&subtitle)
        .args([
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:s",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-c:s",
            "srt",
            "-shortest",
        ])
        .arg(&input)
        .status()
        .expect("生成带字幕的测试视频失败");
    assert!(status.success());
    input
}

/// 生成一段 4 秒的 10-bit PQ（smpte2084）HDR 视频 + 一条音调，用来验证真 HDR 源上
/// 门控**放行**整条 `zscale=t=linear` 色调映射链（SDR 源这条链被 `apply_hdr_gate`
/// 自动跳过，见「滤镜与响度」那条形成对照）。
///
/// libx264 只有 8-bit，10-bit 得用 libx265，并且要把传递曲线写进 HEVC VUI
/// （`-x265-params transfer=16`，16 = smpte2084）——`ffmpeg -i` 读得出 `smpte2084`
/// 才算真 HDR，`media::probe` 的 `is_hdr()` 才认得。
fn sample_hdr(ffmpeg: &Path, dir: &Path) -> PathBuf {
    let input = dir.join("in-hdr.mkv");
    let generated = Command::new(ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=25:duration=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx265",
            "-pix_fmt",
            "yuv420p10le",
            // 把 PQ（smpte2084）传递曲线写进 VUI：`-color_trc` 不会进 VUI，
            // 只有 `-x265-params transfer=16`（16 = smpte2084）才写进去。
            "-x265-params",
            "colorprim=9:transfer=16:colormatrix=9:flags=1",
            "-tag:v",
            "hvc1",
            "-c:a",
            "aac",
        ])
        .arg(&input)
        .status()
        .expect("生成 HDR 测试视频失败");
    assert!(
        generated.success(),
        "生成 HDR 测试视频失败（本机 ffmpeg 需要 10-bit libx265）"
    );
    input
}

/// 真 HDR（PQ）源上 `tonemap_hdr` 应当保留整条 `zscale=t=linear` 色调映射链并真跑通：
/// 这是 `apply_hdr_gate` 的「放行」分支，与 SDR 源被自动降级（见「滤镜与响度」）相对。
#[test]
#[ignore = "需要本机安装 ffmpeg（10-bit libx265 编码器）"]
fn 真hdr素材保留整条色调映射链() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-clip-hdr-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = sample_hdr(&ffmpeg, &dir);

    // 门控的关键输入：probe 必须认得这是 HDR（PQ/HLG 传递曲线），`apply_hdr_gate`
    // 才会保留 `tonemap_hdr`。读不出标签时门控会降级——所以这里先钉住「确实认得」。
    let info = ngy_video_player::media::probe(&input).expect("探测 HDR 源");
    assert!(
        info.color.is_hdr(),
        "源应当被识别为 HDR（smpte2084/arib-std-b67），否则门控会跳过这条链：{:?}",
        info.color.tags
    );

    let output = dir.join("hdr-graded.mkv");
    let request = ClipRequest {
        input,
        output: output.clone(),
        range: ClipRange {
            start: 0.5,
            end: 2.5,
        },
        options: ExportOptions {
            // 真 HDR 源：这条 `zscale` 链必须保留，ffmpeg 要能真跑通。
            tonemap_hdr: true,
            ..ExportOptions::default()
        },
        burn: None,
        loudness: None,
        kind: CutKind::Keep,
        duration: 4.0,
    };
    let (outcome, _progress) = run(request);

    match outcome {
        ClipOutcome::Finished(paths) => assert_eq!(paths, vec![output.clone()]),
        other => panic!("HDR 源的色调映射链被 ffmpeg 拒绝: {other:?}"),
    }
    assert_output(&output);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 烧录内置字幕() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-clip-burn-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = sample_with_subtitle(&ffmpeg, &dir);

    let output = dir.join("burned.mkv");
    let request = ClipRequest {
        input,
        output: output.clone(),
        range: ClipRange {
            start: 0.5,
            end: 3.0,
        },
        options: ExportOptions::default(),
        burn: Some(ngy_video_player::clip::BurnSubtitle {
            stream: 0,
            name: "SRT".to_string(),
        }),
        loudness: None,
        kind: CutKind::Keep,
        duration: 4.0,
    };
    let (outcome, _progress) = run(request);

    match outcome {
        ClipOutcome::Finished(paths) => assert_eq!(paths, vec![output.clone()]),
        other => panic!("烧录字幕失败: {other:?}"),
    }
    assert_output(&output);
    // 烧录之后容器里不该再有字幕流。
    let streams = Command::new(&ffmpeg)
        .args(["-hide_banner", "-i"])
        .arg(&output)
        .output()
        .expect("探测输出文件失败");
    let probe = String::from_utf8_lossy(&streams.stderr).into_owned();
    assert!(
        !probe.contains("Subtitle:"),
        "字幕应当已经烧进画面：{probe}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 用 ffmpeg 探测文件时长（秒）。
fn probe_seconds(ffmpeg: &Path, path: &Path) -> f64 {
    let output = Command::new(ffmpeg)
        .args(["-hide_banner", "-i"])
        .arg(path)
        .output()
        .expect("探测输出文件失败");
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    let start = text.find("Duration: ").expect("没有时长信息") + "Duration: ".len();
    // 形如 `00:00:03.05`，固定 11 个字符。
    let stamp = &text[start..start + 11];
    let parts: Vec<f64> = stamp
        .split(':')
        .filter_map(|part| part.parse().ok())
        .collect();
    assert_eq!(parts.len(), 3, "解析时长失败：{stamp}");
    parts[0] * 3600.0 + parts[1] * 60.0 + parts[2]
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 删除中间段之后首尾接上() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-clip-cutout-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = sample(&ffmpeg, &dir);

    let output = dir.join("cut.mkv");
    let request = ClipRequest {
        input,
        output: output.clone(),
        range: ClipRange {
            start: 1.0,
            end: 2.0,
        },
        options: ExportOptions::default(),
        burn: None,
        loudness: None,
        kind: CutKind::RemoveMiddle,
        duration: 4.0,
    };
    let (outcome, _progress) = run(request);

    match outcome {
        ClipOutcome::Finished(paths) => assert_eq!(paths, vec![output.clone()]),
        other => panic!("删除中间段失败: {other:?}"),
    }
    assert_output(&output);
    // 4 秒去掉 1 秒，剩下约 3 秒。
    let seconds = probe_seconds(&ffmpeg, &output);
    assert!((2.5..3.5).contains(&seconds), "剩余时长不对：{seconds}");

    std::fs::remove_dir_all(&dir).unwrap();
}

fn run_concat(request: ConcatRequest) -> ConcatOutcome {
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let _job = ConcatJob::start(request, tx).expect("启动拼接失败");
    futures::executor::block_on(async {
        while let Some(event) = rx.next().await {
            if let ConcatEvent::Done(outcome) = event {
                return outcome;
            }
        }
        panic!("任务没有回报结果");
    })
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 两个文件按顺序拼成一个() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-concat-e2e-{}", std::process::id()));
    let first = dir.join("a");
    let second = dir.join("b");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let a = sample(&ffmpeg, &first);
    let b = sample(&ffmpeg, &second);

    let output = dir.join("joined.mkv");
    let outcome = run_concat(ConcatRequest {
        inputs: vec![a, b],
        output: output.clone(),
    });
    match outcome {
        ConcatOutcome::Finished(path) => assert_eq!(path, output),
        other => panic!("拼接失败: {other:?}"),
    }
    assert_output(&output);
    // 两段各 4 秒。
    let seconds = probe_seconds(&ffmpeg, &output);
    assert!((7.0..9.0).contains(&seconds), "拼接后时长不对：{seconds}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 在切点处分成两个文件() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-clip-split-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = sample(&ffmpeg, &dir);

    let request = ClipRequest {
        output: ngy_video_player::clip::split_output_paths(&input).0,
        input: input.clone(),
        range: ClipRange {
            start: 1.5,
            end: 3.0,
        },
        options: ExportOptions::default(),
        burn: None,
        loudness: None,
        kind: CutKind::Split,
        duration: 4.0,
    };
    let (outcome, _progress) = run(request);

    let paths = match outcome {
        ClipOutcome::Finished(paths) => paths,
        other => panic!("分割失败: {other:?}"),
    };
    assert_eq!(paths.len(), 2, "分割应当写出两个文件");
    for path in &paths {
        assert_output(path);
    }
    // 4 秒在 1.5 秒处切开：前半 1.5 秒、后半 2.5 秒。
    let head = probe_seconds(&ffmpeg, &paths[0]);
    let tail = probe_seconds(&ffmpeg, &paths[1]);
    assert!((1.2..1.8).contains(&head), "前半时长不对：{head}");
    assert!((2.2..2.8).contains(&tail), "后半时长不对：{tail}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 裁切一段真实视频() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-clip-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = sample(&ffmpeg, &dir);

    let output = dir.join("out.mkv");
    let request = ClipRequest {
        input,
        output: output.clone(),
        range: ClipRange {
            start: 1.0,
            end: 3.0,
        },
        options: ExportOptions::default(),
        burn: None,
        loudness: None,
        kind: CutKind::Keep,
        duration: 4.0,
    };
    let (outcome, progress) = run(request);

    match outcome {
        ClipOutcome::Finished(paths) => assert_eq!(paths, vec![output.clone()]),
        other => panic!("裁切失败: {other:?}"),
    }
    assert!(!progress.is_empty(), "应当收到进度事件");
    assert!(
        progress.last().is_some_and(|value| *value > 0.0),
        "进度应当往前走"
    );
    assert_output(&output);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 滤镜与响度处理能被_ffmpeg_接受() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-clip-filter-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = sample(&ffmpeg, &dir);

    let output = dir.join("filtered.mkv");
    let request = ClipRequest {
        input,
        output: output.clone(),
        range: ClipRange {
            start: 0.5,
            end: 2.5,
        },
        options: ExportOptions {
            tonemap_hdr: true,
            deinterlace: true,
            denoise: true,
            sharpen: true,
            normalize_audio: true,
            // 一并验证恒定帧率、时间戳修复、漂移校正与音频延迟的真实参数。
            force_cfr: true,
            fix_timestamps: true,
            sync_audio: true,
            audio_offset: 0.2,
            ..ExportOptions::default()
        },
        burn: None,
        loudness: None,
        kind: CutKind::Keep,
        duration: 4.0,
    };
    let (outcome, _progress) = run(request);

    match outcome {
        ClipOutcome::Finished(paths) => assert_eq!(paths, vec![output.clone()]),
        other => panic!("滤镜链被 ffmpeg 拒绝: {other:?}"),
    }
    assert_output(&output);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 导出_hls_切片() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-clip-hls-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = sample(&ffmpeg, &dir);

    let output = dir.join("out.m3u8");
    let request = ClipRequest {
        input,
        output: output.clone(),
        range: ClipRange {
            start: 0.0,
            end: 4.0,
        },
        options: ExportOptions {
            format: OutputFormat::Hls,
            ..ExportOptions::default()
        },
        burn: None,
        loudness: None,
        kind: CutKind::Keep,
        duration: 4.0,
    };
    let (outcome, _progress) = run(request);

    match outcome {
        ClipOutcome::Finished(paths) => assert_eq!(paths, vec![output.clone()]),
        other => panic!("HLS 导出失败: {other:?}"),
    }
    assert!(output.is_file(), "播放列表不存在");
    let segments = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".ts"))
        .count();
    assert!(segments > 0, "没有生成任何 .ts 分片");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 无损流复制一段真实视频() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-clip-copy-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = sample(&ffmpeg, &dir);

    let output = dir.join("copy.mkv");
    let request = ClipRequest {
        input,
        output: output.clone(),
        range: ClipRange {
            start: 1.0,
            end: 3.0,
        },
        options: ExportOptions {
            mode: ExportMode::Copy,
            ..ExportOptions::default()
        },
        burn: None,
        loudness: None,
        kind: CutKind::Keep,
        duration: 4.0,
    };
    let (outcome, _progress) = run(request);

    match outcome {
        ClipOutcome::Finished(paths) => assert_eq!(paths, vec![output.clone()]),
        other => panic!("无损剪切失败: {other:?}"),
    }
    assert_output(&output);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 按大小切分成多段() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    // 目录名要避开上面那条分割测试：两条测试并行跑，共用一个目录会互相删文件。
    let dir = std::env::temp_dir().join(format!("ngy-clip-split-size-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // 切分只在关键帧上发生（这里每 6 秒一个），源要够长才有几段：
    // 30 秒测试图案编出来约 4.5MB，按 1MB 一段应当在 6 秒处下刀。
    let input = dir.join("big.mp4");
    let generated = Command::new(&ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=25:duration=30",
            "-c:v",
            "libx264",
            "-b:v",
            "4000k",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&input)
        .status()
        .expect("生成测试视频失败");
    assert!(generated.success());

    let output = dir.join("split.mkv");
    let request = ClipRequest {
        input,
        output: output.clone(),
        range: ClipRange {
            start: 0.0,
            end: 30.0,
        },
        options: ExportOptions {
            format: OutputFormat::Split,
            split_mb: 1,
            // 固定码率：测试图案用 CRF 压得只剩几十 KB，按 1MB 切根本切不开。
            rate_control: ngy_video_player::clip::RateControl::Bitrate,
            bitrate_kbps: 4_000,
            ..ExportOptions::default()
        },
        burn: None,
        loudness: None,
        kind: CutKind::Keep,
        duration: 30.0,
    };
    let (outcome, _progress) = run(request);

    let files = match outcome {
        ClipOutcome::Finished(files) => files,
        other => panic!("按大小切分失败: {other:?}"),
    };
    assert!(files.len() >= 2, "只切出了 {} 段", files.len());
    for file in &files {
        assert_output(file);
    }
    // 临时文件不能留下，否则导出成功却在目录里留一堆垃圾。
    assert!(!dir.join("split.part.mkv").exists(), "临时文件没删掉");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "需要本机安装 ffmpeg"]
fn 批处理逐个文件整段导出() {
    let ffmpeg = ngy_video_player::platform::ffmpeg::executable().expect("本机没有 ffmpeg");
    let dir = std::env::temp_dir().join(format!("ngy-clip-batch-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let first = sample(&ffmpeg, &dir);
    // 同一目录下的第二个文件：落点按名字错开，不能互相覆盖。
    let second = dir.join("in2.mp4");
    std::fs::copy(&first, &second).unwrap();

    let items = plan_batch(&[first.clone(), second.clone()], OutputFormat::Mkv);
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let _job = BatchJob::start(items, ExportOptions::default(), tx).expect("启动批处理失败");

    let (summary, progress) = futures::executor::block_on(async {
        let mut progress = 0;
        while let Some(event) = rx.next().await {
            match event {
                BatchEvent::Progress { .. } => progress += 1,
                BatchEvent::ItemStarted { .. } | BatchEvent::ItemFinished { .. } => {}
                BatchEvent::Finished(BatchOutcome::Done(summary)) => return (summary, progress),
                BatchEvent::Finished(BatchOutcome::Cancelled(_)) => panic!("不该被取消"),
            }
        }
        panic!("批处理没有回报结果");
    });

    assert!(progress > 0, "应当收到每个文件的进度");
    assert!(
        summary.failures.is_empty(),
        "有文件处理失败：{:?}",
        summary.failures
    );
    assert_eq!(summary.outputs.len(), 2);
    for output in &summary.outputs {
        assert_output(output);
    }
    assert_eq!(summary.skipped, 0);

    std::fs::remove_dir_all(&dir).unwrap();
}
