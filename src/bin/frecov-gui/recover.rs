//! Background worker that copies selected results to the output folder, then checks
//! and repairs each recovered file.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(crate) fn recover(
    src: &dyn Source,
    spec: &str,
    rows: Vec<Row>,
    out: &Path,
    write_report: bool,
    repair_on: bool,
    salvage_on: bool,
    o: &Out,
    stop: &AtomicBool,
) -> Result<String, String> {
    safety::check_output(spec, out).map_err(|e| format!("{e:#}"))?;
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let mut report: Box<dyn Write> = if write_report {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(out.join("recover_report.csv"))
            .map_err(|e| e.to_string())?;
        let fresh = f.metadata().map(|m| m.len() == 0).unwrap_or(false);
        let mut b: Box<dyn Write> = Box::new(f);
        if fresh {
            let _ = b.write_all(
                csv_line(&[
                    "source",
                    "name",
                    "type",
                    "size",
                    "status",
                    "modified",
                    "saved_as",
                    "unreadable_bytes",
                    "integrity",
                    "repaired_as",
                ])
                .as_bytes(),
            );
        }
        b
    } else {
        Box::new(std::io::sink())
    };
    let total: u64 = rows.iter().map(|r| r.size).sum();
    o.log(
        Level::Info,
        format!(
            "Recovering {} file(s), {} → {}",
            rows.len(),
            human(total),
            out.display()
        ),
    );
    let (mut done, mut ok, mut failed) = (0u64, 0usize, 0usize);
    let mut th = Throttle::new(100);
    for r in &rows {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if th.ready() {
            o.send(Msg::Progress {
                phase: format!(
                    "Recovering {} of {} · {}",
                    ok + failed + 1,
                    rows.len(),
                    r.name
                ),
                done,
                total,
                bytes: true,
            });
        }
        // overwritten: only what survived inside the old place can be saved
        let salvaging = salvage_on
            && r.copy.is_none()
            && matches!(&r.loc, Loc::File { file, .. } if file.status == Status::Overwritten);
        let res: Result<(PathBuf, u64), String> = match (&r.loc, &r.copy) {
            (Loc::File { part, fs, file, .. }, Some(c)) => {
                let dest = unique(safe_join(
                    &out.join(format!("p{part}_{}_copies", fs.to_ascii_lowercase())),
                    &file.path,
                ));
                carve::extract(src, c, &dest)
                    .map(|b| (dest, b))
                    .map_err(|e| e.to_string())
            }
            (Loc::Carved(f), _) => {
                let dest = unique(out.join("carved").join(f.ext).join(&r.name));
                carve::extract(src, f, &dest)
                    .inspect(|_| frecov::util::set_mtime(&dest, r.mtime))
                    .map(|b| (dest, b))
                    .map_err(|e| e.to_string())
            }
            (
                Loc::File {
                    part,
                    fs,
                    start,
                    len,
                    file,
                },
                None,
            ) => {
                let nothing = matches!(
                    file.status,
                    Status::NoData | Status::Erased | Status::Unsupported(_)
                );
                if nothing {
                    Err(format!("nothing recoverable ({})", file.status.label()))
                } else if salvaging {
                    let sub = SubSource::new(src, *start, *len);
                    let dir = out.join(format!("p{part}_{}", fs.to_ascii_lowercase()));
                    salvage(&sub, file, &r.ext, &dir)
                } else {
                    let sub = SubSource::new(src, *start, *len);
                    let dest = unique(safe_join(
                        &out.join(format!("p{part}_{}", fs.to_ascii_lowercase())),
                        &file.path,
                    ));
                    rfs::recover(&sub, file, &dest)
                        .map(|b| (dest, b))
                        .map_err(|e| e.to_string())
                }
            }
        };
        done += r.size;
        match res {
            Ok((dest, bad)) => {
                ok += 1;
                let rel = dest
                    .strip_prefix(out)
                    .unwrap_or(&dest)
                    .display()
                    .to_string();
                if bad > 0 {
                    o.log(
                        Level::Warn,
                        format!("{} → {rel}: {} unreadable bytes zero-filled", r.name, bad),
                    );
                } else {
                    o.log(
                        Level::Debug,
                        format!("saved {} ({}) → {rel}", r.name, human(r.size)),
                    );
                }
                let (health, fixed, outcome) = if salvaging {
                    o.log(
                        Level::Ok,
                        format!(
                            "{}: overwritten, but its camera preview survived → {rel}",
                            r.name
                        ),
                    );
                    (
                        "overwritten".into(),
                        rel.clone(),
                        Outcome::Repaired(format!("only the camera preview survived: {rel}")),
                    )
                } else if repair_on {
                    check_and_repair(&dest, &r.ext, r.size, &rel, o)
                } else {
                    (String::new(), String::new(), Outcome::NotChecked)
                };
                o.send(Msg::Saved(Saved {
                    name: r.name.clone(),
                    path: Some(dest.clone()),
                    size: r.size,
                    bad,
                    outcome,
                }));
                let _ = report.write_all(
                    csv_line(&[
                        spec,
                        &r.name,
                        &r.ext,
                        &r.size.to_string(),
                        &r.status_text(),
                        &r.when,
                        &rel,
                        &bad.to_string(),
                        &health,
                        &fixed,
                    ])
                    .as_bytes(),
                );
            }
            Err(e) => {
                failed += 1;
                o.log(Level::Error, format!("{}: {e}", r.name));
                o.send(Msg::Saved(Saved {
                    name: r.name.clone(),
                    path: None,
                    size: r.size,
                    bad: 0,
                    outcome: Outcome::Failed(e),
                }));
            }
        }
    }
    o.send(Msg::Progress {
        phase: "Recover".into(),
        done,
        total,
        bytes: true,
    });
    let stopped = if stop.load(Ordering::Relaxed) {
        " (stopped)"
    } else {
        ""
    };
    Ok(format!(
        "recovered {ok} file(s), {failed} failed{stopped} → {}",
        out.display()
    ))
}

/// Save the camera preview that survived in an overwritten photo's old place as
/// `name.preview.jpg` under `dir`.
fn salvage(
    sub: &dyn Source,
    file: &rfs::FoundFile,
    ext: &str,
    dir: &Path,
) -> Result<(PathBuf, u64), String> {
    let e = norm_ext(ext);
    if !repair::PREVIEW_EXTS.contains(&e.as_str()) {
        return Err("overwritten: other files now use its place on the disk".into());
    }
    if file.size > 512 << 20 {
        return Err("overwritten (too big to search for a preview)".into());
    }
    let mut data = Vec::with_capacity(file.size as usize);
    rfs::write_content(sub, file, &mut data).map_err(|e| e.to_string())?;
    let x = repair::salvage(&e, &data)
        .ok_or("overwritten: no complete preview survived in its old place")?;
    let stem = file
        .path
        .rsplit_once('.')
        .map_or(file.path.as_str(), |s| s.0);
    let dest = unique(safe_join(dir, &format!("{stem}.{}.{}", x.tag, x.ext)));
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    std::fs::write(&dest, &x.data).map_err(|e| e.to_string())?;
    Ok((dest, 0))
}

/// Verify a recovered file's structure; if damaged, write repaired copies next to it
/// (`name.repaired.ext`, `name.thumbnail.jpg`). Returns (integrity, repaired files, outcome).
pub(crate) fn check_and_repair(
    dest: &Path,
    ext: &str,
    size: u64,
    rel: &str,
    o: &Out,
) -> (String, String, Outcome) {
    let ext = norm_ext(ext);
    let unchecked = |why: &str| (why.to_string(), String::new(), Outcome::NotChecked);
    if !repair::supported(&ext) {
        return unchecked("not checked");
    }
    if size > 512 << 20 {
        return unchecked("not checked (over 512 MiB)");
    }
    let Ok(data) = std::fs::read(dest) else {
        return unchecked("not checked (read failed)");
    };
    let health = repair::check(&ext, &data);
    let repair::Health::Damaged(why) = &health else {
        let o = if health == repair::Health::Ok {
            Outcome::Intact
        } else {
            Outcome::NotChecked
        };
        return (health.label(), String::new(), o);
    };
    o.log(Level::Warn, format!("{rel}: damaged ({why})"));
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut made = Vec::new();
    for f in repair::repair(&ext, &data) {
        let p = unique(dest.with_file_name(format!("{stem}.{}.{}", f.tag, f.ext)));
        match std::fs::write(&p, &f.data) {
            Ok(()) => {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                o.log(Level::Ok, format!("  {} → {name}: {}", f.tag, f.note));
                made.push(name);
            }
            Err(e) => o.log(Level::Error, format!("  writing {}: {e}", p.display())),
        }
    }
    if made.is_empty() {
        o.log(
            Level::Debug,
            format!("  {rel}: no automatic repair possible for this damage"),
        );
    }
    let outcome = if made.is_empty() {
        Outcome::Damaged(why.clone())
    } else {
        Outcome::Repaired(made.join(", "))
    };
    (health.label(), made.join(" | "), outcome)
}

// ---- preview ------------------------------------------------------------------------------

pub(crate) fn is_image(ext: &str) -> bool {
    matches!(
        ext,
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "tif" | "tiff"
    )
}

pub(crate) fn is_zip(ext: &str) -> bool {
    matches!(
        ext,
        "zip" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "epub" | "apk" | "jar"
    )
}

/// How a carved file's length was worked out, for the preview panel.
pub(crate) fn carve_method(ext: &str) -> &'static str {
    let id = SIGS
        .iter()
        .find(|s| s.exts.contains(&ext))
        .map_or("", |s| s.id);
    match id {
        "jpg" => "JPEG markers walked to end-of-image (FF D9)",
        "png" => "PNG chunks walked to IEND",
        "gif" => "GIF blocks walked to the trailer",
        "bmp" => "size field in the BMP header",
        "tif" => "TIFF image directories and strips",
        "pdf" => "last %%EOF, incremental updates included",
        "zip" => "ZIP entries → central directory → end record",
        "ole" => "OLE2 sector allocation table",
        "7z" => "7z header: next-header offset + size",
        "sqlite" => "page size × page count in the header",
        "mp4" => "MP4/MOV box (atom) chain",
        "riff" => "RIFF chunk size",
        "mp3" => "ID3 tag + MPEG frame chain",
        "exe" => "PE section table + certificate",
        _ => "file structure",
    }
}
