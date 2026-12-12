# resolve_bridge.py — Bartleby ↔ DaVinci Resolve (Studio) scripting bridge.
#
# Embedded in the Bartleby binary (resolve.rs) and run with Resolve's own
# Python (ResolvePython, Resolve ≥ 21.1) or a system Python 3 with the
# RESOLVE_SCRIPT_* variables. One request per process: a JSON object
# {"cmd": …, "args": {…}} on stdin, one JSON line on stdout:
# {"ok": true, "data": …} or {"ok": false, "error": …, "code": …}.
#
# Commands: status, projects, project_info, send, render_status, finish.
# Proxies for editing (Premiere / Final Cut / Resolve, or Avid with an ALE):
# the clips go on proxy timelines in the card's bin ("A001 proxies"; one per
# card subfolder × resolution × frame rate, so frames are never letterboxed),
# rendered as "Individual clips" — each file keeps its source name and source
# timecode, its reel name is set (the file name) when the camera gave none —
# into a chosen folder that mirrors the card's subfolders. The conform back to
# the camera files goes by file name / reel and timecode; linking them as
# proxies inside this Resolve project is optional. The proxy timelines stay in
# the project (to render again later); finished render jobs leave the queue.

import json
import os
import sys


class BridgeError(Exception):
    def __init__(self, message, code="error"):
        super().__init__(message)
        self.code = code


def connect():
    try:
        import DaVinciResolveScript as dvr
    except ImportError as e:
        raise BridgeError("Resolve's scripting module was not found (%s)." % e, "no_module")
    resolve = dvr.scriptapp("Resolve")
    if not resolve:
        raise BridgeError("DaVinci Resolve is not running, or external scripting is off "
                          "(Resolve → Preferences → System → General → External scripting using: Local).",
                          "not_running")
    return resolve


# ── Projects ──────────────────────────────────────────────────────────────────

def walk_projects(pm, prefix=""):
    out = []
    for name in pm.GetProjectListInCurrentFolder() or []:
        out.append(prefix + name)
    for folder in pm.GetFolderListInCurrentFolder() or []:
        if pm.OpenFolder(folder):
            out.extend(walk_projects(pm, prefix + folder + "/"))
            pm.GotoParentFolder()
    return out


def open_project(resolve, path):
    """Opens the project at 'Folder/Sub/Name' (saving the current one) unless
    it is already the current one. Returns the project."""
    pm = resolve.GetProjectManager()
    current = pm.GetCurrentProject()
    name = path.split("/")[-1]
    if current and current.GetName() == name:
        return current
    if current:
        pm.SaveProject()
    pm.GotoRootFolder()
    for folder in path.split("/")[:-1]:
        if not pm.OpenFolder(folder):
            raise BridgeError("Project folder not found: %s" % folder, "not_found")
    project = pm.LoadProject(name)
    if not project:
        raise BridgeError("Could not open the project %r (is a dialog open in Resolve?)." % path, "blocked")
    return project


def project_settings(project):
    s = project.GetSetting() or {}
    managed = s.get("colorScienceMode", "")
    if s.get("isAutoColorManage") == "1":
        colour = "Resolve Color Management (%s)" % s.get("rcmPresetMode", "")
    elif managed == "davinciYRGBColorManagedv2":
        colour = "DaVinci YRGB Color Managed — %s" % s.get("colorSpaceTimeline", "")
    elif managed.startswith("acescc") or managed.startswith("aces"):
        colour = managed.upper().replace("ACESCCT", "ACEScct").replace("ACESCC", "ACEScc")
    else:
        colour = "DaVinci YRGB"
    return {
        "width": s.get("timelineResolutionWidth", ""),
        "height": s.get("timelineResolutionHeight", ""),
        "fps": str(s.get("timelineFrameRate", "")),
        "colour": colour,
    }


# ── Media pool ────────────────────────────────────────────────────────────────

def walk_bins(folder, prefix=""):
    out = []
    for sub in folder.GetSubFolderList() or []:
        path = prefix + sub.GetName()
        out.append(path)
        out.extend(walk_bins(sub, path + "/"))
    return out


def find_or_make_bin(media_pool, path):
    folder = media_pool.GetRootFolder()
    for part in [p.strip() for p in path.split("/") if p.strip()]:
        sub = next((f for f in folder.GetSubFolderList() or [] if f.GetName() == part), None)
        if sub is None:
            sub = media_pool.AddSubFolder(folder, part)
            if sub is None:
                raise BridgeError("Could not create the bin %r (is a dialog open in Resolve?)." % part, "blocked")
        folder = sub
    return folder


def all_clips(folder):
    clips = list(folder.GetClipList() or [])
    for sub in folder.GetSubFolderList() or []:
        clips.extend(all_clips(sub))
    return clips


def clip_path(clip):
    try:
        return clip.GetClipProperty("File Path") or ""
    except Exception:
        return ""


def is_video(clip):
    kind = (clip.GetClipProperty("Type") or "").lower()
    return "video" in kind or "still" in kind or "image" in kind


def inside(path, folder):
    folder = os.path.normpath(folder)
    return os.path.normpath(path).startswith(folder + os.sep) or os.path.normpath(path) == folder


def timelines(project):
    return [project.GetTimelineByIndex(i) for i in range(1, (project.GetTimelineCount() or 0) + 1)]


def unique_timeline_name(project, name):
    names = {t.GetName() for t in timelines(project) if t}
    if name not in names:
        return name
    n = 2
    while "%s %d" % (name, n) in names:
        n += 1
    return "%s %d" % (name, n)


# ── Commands ──────────────────────────────────────────────────────────────────

def cmd_status(resolve, args):
    pm = resolve.GetProjectManager()
    project = pm.GetCurrentProject()
    return {
        "product": resolve.GetProductName(),
        "version": resolve.GetVersionString(),
        "studio": bool(resolve.IsStudio()),
        "project": project.GetName() if project else "",
        # None while a modal dialog (e.g. "Missing Packages") holds the UI.
        "page": resolve.GetCurrentPage(),
    }


def cmd_projects(resolve, args):
    pm = resolve.GetProjectManager()
    current = pm.GetCurrentProject()
    pm.GotoRootFolder()
    return {"current": current.GetName() if current else "", "projects": walk_projects(pm)}


def render_options(project):
    formats = project.GetRenderFormats() or {}
    out = []
    for name, ext in sorted(formats.items()):
        codecs = project.GetRenderCodecs(ext) or {}
        out.append({"name": name, "ext": ext,
                    "codecs": [{"name": c, "label": d} for d, c in sorted(codecs.items())]})
    return out


def cmd_project_info(resolve, args):
    project = open_project(resolve, args["project"])
    pool = project.GetMediaPool()
    try:
        burn_ins = list(resolve.GetBurnInPresetList() or [])
    except Exception:
        burn_ins = []
    return {
        "burn_ins": burn_ins,
        "project": project.GetName(),
        "settings": project_settings(project),
        "bins": walk_bins(pool.GetRootFolder()),
        "timelines": [t.GetName() for t in timelines(project) if t],
        "formats": render_options(project),
    }


def proxy_size(width, height, size):
    """Proxy frame for a source frame: 'half', 'quarter', 'hd' (fits 1920
    wide) or 'source'. Even numbers, aspect kept."""
    if size == "half":
        f = 0.5
    elif size == "quarter":
        f = 0.25
    elif size == "hd":
        f = min(1.0, 1920.0 / width)
    else:
        f = 1.0
    even = lambda v: max(2, int(round(v * f / 2.0)) * 2)
    return even(width), even(height)


def cmd_send(resolve, args):
    """Imports a media folder into a bin, optionally builds or extends a
    timeline, and optionally starts proxy renders. Returns what it did and
    the render jobs to follow with render_status / link."""
    media = args["media"]
    if not os.path.isdir(media):
        raise BridgeError("The media folder does not exist: %s" % media, "not_found")
    project = open_project(resolve, args["project"])
    pool = project.GetMediaPool()
    target = find_or_make_bin(pool, args.get("bin") or os.path.basename(media.rstrip("/\\")))

    # Clips already imported from this folder are reused, not imported twice.
    existing = [c for c in all_clips(target) if inside(clip_path(c), media)]
    if existing:
        clips = existing
        imported = 0
    else:
        pool.SetCurrentFolder(target)
        clips = resolve.GetMediaStorage().AddItemListToMediaPool([media]) or []
        imported = len(clips)
        if not clips:
            raise BridgeError("Resolve imported nothing from %s." % media, "empty")
    video = [c for c in clips if is_video(c)]
    result = {"bin": args.get("bin", ""), "imported": imported, "reused": len(existing),
              "timeline": "", "jobs": []}

    # Timeline: none, a new one, or appended to an existing one.
    tl_mode = args.get("timeline_mode", "none")
    if tl_mode == "new":
        name = unique_timeline_name(project, args.get("timeline_name") or "Timeline")
        pool.SetCurrentFolder(target)
        tl = pool.CreateTimelineFromClips(name, clips)
        if not tl:
            raise BridgeError("Could not create the timeline %r." % name)
        result["timeline"] = tl.GetName()
    elif tl_mode == "existing":
        tl = next((t for t in timelines(project) if t and t.GetName() == args.get("timeline_name")), None)
        if not tl:
            raise BridgeError("Timeline not found: %s" % args.get("timeline_name"), "not_found")
        project.SetCurrentTimeline(tl)
        pool.AppendToTimeline(clips)
        result["timeline"] = tl.GetName()

    proxy = args.get("proxy") or {}
    if proxy.get("enabled") and video:
        result["jobs"], result["proxy_timelines"] = start_proxies(resolve, project, pool, target, video, media, proxy)
    return result


def start_proxies(resolve, project, pool, target, clips, media, proxy):
    root = proxy.get("folder") or "Proxy"
    root = root if os.path.isabs(root) else os.path.join(media, root)
    ext = proxy["ext"]
    if not project.SetCurrentRenderFormatAndCodec(ext, proxy["codec"]):
        raise BridgeError("Resolve refused the format %s / codec %s." % (ext, proxy["codec"]))

    # One proxy timeline per card subfolder × resolution × frame rate.
    groups = {}
    for c in clips:
        res = (c.GetClipProperty("Resolution") or "").lower().split("x")
        try:
            w, h = int(res[0]), int(res[1])
        except (ValueError, IndexError):
            continue
        src = clip_path(c)
        rel = os.path.relpath(os.path.dirname(src), media) if src else "."
        rel = "" if rel in (".", "") or rel.startswith("..") else rel
        groups.setdefault((rel, w, h, c.GetClipProperty("FPS") or ""), []).append(c)

    card = (walk_path(pool, target) or [os.path.basename(media.rstrip("/\\"))])[-1]
    project.SetCurrentRenderMode(0)   # Individual clips: source names and timecodes
    jobs, proxy_tls = [], []
    for (rel, w, h, fps), group in sorted(groups.items()):
        # The reel is what the conform matches: the file name when the camera gave none.
        for c in group:
            if not (c.GetClipProperty("Reel Name") or "").strip():
                stem = os.path.splitext(os.path.basename(clip_path(c)) or c.GetName())[0]
                c.SetClipProperty("Reel Name", stem)
        pool.SetCurrentFolder(target)
        name = "%s proxies" % card
        if len(groups) > 1:   # several folders or formats on the card
            name += " — %s%dx%d %s fps" % (rel.replace(os.sep, "/") + " " if rel else "", w, h, fps)
        tl = pool.CreateEmptyTimeline(unique_timeline_name(project, name.strip()))
        if not tl:
            continue
        tl.SetSetting("useCustomSettings", "1")
        tl.SetSetting("timelineResolutionWidth", str(w))
        tl.SetSetting("timelineResolutionHeight", str(h))
        if fps:
            tl.SetSetting("timelineFrameRate", str(fps))
        project.SetCurrentTimeline(tl)
        items = pool.AppendToTimeline(group) or []
        proxy_tls.append(tl.GetName())
        out_dir = os.path.join(root, rel) if rel else root
        os.makedirs(out_dir, exist_ok=True)
        pw, ph = proxy_size(w, h, proxy.get("size", "hd"))
        project.SetRenderSettings({
            "SelectAllFrames": True,
            "TargetDir": out_dir,
            "ExportVideo": True,
            "ExportAudio": True,
            "FormatWidth": pw,
            "FormatHeight": ph,
            "DataBurnIn": proxy.get("burn_in") or "None",
        })
        job = project.AddRenderJob()
        if not job:
            continue
        if proxy.get("ale"):
            ale = os.path.join(out_dir, (rel or os.path.basename(media.rstrip("/\\"))).replace(os.sep, "_") + ".ale")
            tl.Export(ale, resolve.EXPORT_ALE, resolve.EXPORT_NONE)
        files = []
        for item in items:
            mpi = item.GetMediaPoolItem()
            if mpi and is_video(mpi):
                stem = os.path.splitext(os.path.basename(clip_path(mpi)) or mpi.GetName())[0]
                files.append({"clip": mpi.GetUniqueId(), "source": clip_path(mpi),
                              "proxy": os.path.join(out_dir, stem + "." + ext)})
        jobs.append({"id": job, "dir": out_dir, "files": files})
    if jobs:
        project.StartRendering([j["id"] for j in jobs], False)
    return jobs, proxy_tls


def walk_path(pool, folder):
    """Path of a bin from the root, as a list of names."""
    def find(cur, trail):
        for sub in cur.GetSubFolderList() or []:
            if sub.GetUniqueId() == folder.GetUniqueId():
                return trail + [sub.GetName()]
            hit = find(sub, trail + [sub.GetName()])
            if hit:
                return hit
        return None
    return find(pool.GetRootFolder(), []) or []


def cmd_render_status(resolve, args):
    project = open_project(resolve, args["project"])
    out, done, failed, pct = [], 0, 0, 0
    for jid in args.get("jobs", []):
        st = project.GetRenderJobStatus(jid) or {}
        status = st.get("JobStatus", "")
        out.append({"id": jid, "status": status, "percent": st.get("CompletionPercentage", 0)})
        if status == "Complete":
            done += 1
            pct += 100
        elif status in ("Failed", "Cancelled", "Background Render Cancelled", ""):
            failed += 1
            pct += 100
        else:
            pct += st.get("CompletionPercentage", 0) or 0
    total = len(out)
    return {"jobs": out, "done": done, "failed": failed, "total": total,
            "percent": int(pct / total) if total else 100,
            "finished": done + failed == total, "rendering": bool(project.IsRenderingInProgress())}


def cmd_finish(resolve, args):
    """After the renders: checks every proxy is there under its source name,
    links them as proxies in this project when asked, and removes the
    finished render jobs from the queue (failed ones stay, to retry). The
    proxy timelines stay."""
    project = open_project(resolve, args["project"])
    pool = project.GetMediaPool()
    link = bool(args.get("link"))
    by_id = {c.GetUniqueId(): c for c in all_clips(pool.GetRootFolder())} if link else {}
    rendered, linked, missing, other = 0, 0, [], []
    for job in args.get("jobs", []):
        expected = {os.path.basename(f["proxy"]) for f in job.get("files", [])}
        for f in job.get("files", []):
            if not os.path.exists(f["proxy"]):
                missing.append(os.path.basename(f["proxy"]))
                continue
            rendered += 1
            clip = by_id.get(f["clip"])
            if clip and clip.LinkProxyMedia(f["proxy"]):
                linked += 1
        # Files Resolve wrote under another name: the conform would miss them.
        try:
            names = os.listdir(job.get("dir", ""))
        except OSError:
            names = []
        ext = os.path.splitext(next(iter(expected), ""))[1]
        other += [n for n in names if n.endswith(ext) and n not in expected]
        if (project.GetRenderJobStatus(job["id"]) or {}).get("JobStatus") == "Complete":
            project.DeleteRenderJob(job["id"])
    return {"rendered": rendered, "linked": linked, "missing": missing, "renamed": sorted(other)}


COMMANDS = {
    "status": cmd_status,
    "projects": cmd_projects,
    "project_info": cmd_project_info,
    "send": cmd_send,
    "render_status": cmd_render_status,
    "finish": cmd_finish,
}


def handle(request, resolve=None):
    try:
        fn = COMMANDS.get(request.get("cmd"))
        if not fn:
            raise BridgeError("Unknown command %r." % request.get("cmd"))
        resolve = resolve or connect()
        return {"ok": True, "data": fn(resolve, request.get("args") or {})}
    except BridgeError as e:
        return {"ok": False, "error": str(e), "code": e.code}
    except Exception as e:   # an API call that failed in an unexpected way
        return {"ok": False, "error": "%s: %s" % (type(e).__name__, e), "code": "error"}


def main():
    request = json.loads(sys.stdin.read() or "{}")
    sys.stdout.write("\n" + json.dumps(handle(request)) + "\n")
    sys.stdout.flush()


if __name__ == "__main__":
    main()
