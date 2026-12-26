# resolve_bridge.py — Bartleby ↔ DaVinci Resolve (Studio) scripting bridge.
#
# Embedded in the Bartleby binary (resolve.rs) and run with Resolve's own
# Python (ResolvePython, Resolve ≥ 21.1) or a system Python 3 with the
# RESOLVE_SCRIPT_* variables. One request per process: a JSON object
# {"cmd": …, "args": {…}} on stdin, one JSON line on stdout:
# {"ok": true, "data": …} or {"ok": false, "error": …, "code": …}.
#
# Commands: status, projects, project_info, send.
# The timeline and the proxies use the card's camera files only: one kind of
# video file (extension + codec, the one with the most bytes), never stills
# (thumbnails) nor the camera's own proxy folders (SUB, Proxy…). Shots of
# several resolutions are mixed, as on the card, on a timeline that uses the
# project's settings, or the job's own (Format / Color) when it chose them.
# Proxies for editing (Premiere / Final Cut / Resolve, or Avid with an ALE):
# one render job from the job's one timeline, as "Individual clips" — each
# file keeps its source name and source timecode, its reel name is set (the
# file name) when the camera gave none — into one chosen folder, at the
# timeline's framing scaled down. The conform back to the
# camera files goes by file name / reel and timecode. The render job is only
# queued: the DIT checks it in Resolve and starts the render there (Deliver
# page), after changing its settings if need be.

import json
import os
import re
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


RES_RE = re.compile(r"(\d+)\s*[x\u00d7X]\s*(\d+)")


def clip_resolution(clip):
    """(width, height) from the clip's "Resolution" ("3840x2160"), or None."""
    m = RES_RE.search(clip.GetClipProperty("Resolution") or "")
    return (int(m.group(1)), int(m.group(2))) if m else None


STILL_EXTS = {".jpg", ".jpeg", ".png", ".bmp", ".gif", ".heic", ".webp"}


def is_still(clip):
    """A single picture (a card's thumbnails…): no timeline, no proxy.
    Image sequences (DPX, EXR, TIFF…) come as one clip with many frames."""
    kind = (clip.GetClipProperty("Type") or "").lower()
    if "still" in kind or "fixe" in kind:
        return True
    try:
        frames = int(float(clip.GetClipProperty("Frames") or 0))
    except (TypeError, ValueError):
        frames = 0
    return os.path.splitext(clip_path(clip))[1].lower() in STILL_EXTS and frames <= 1


def is_video(clip):
    """A clip with pictures. "Type" follows Resolve's interface language
    ("Vidéo + Audio"…), so a frame size is the first clue: audio has none."""
    if clip_resolution(clip):
        return True
    kind = (clip.GetClipProperty("Type") or "").lower()
    return any(k in kind for k in ("video", "vidéo", "vídeo", "still", "image"))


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


def storage_volumes(resolve):
    """Resolve's Media Storage locations (Preferences → System → Media
    Storage). Resolve refuses, without a word, a render job whose output
    folder is outside them."""
    try:
        return [v for v in (resolve.GetMediaStorage().GetMountedVolumeList() or []) if v]
    except Exception:
        return []


def in_storage(path, volumes):
    """None when Resolve can render into path, else the reason."""
    if not volumes:
        return None   # unknown: let Resolve decide
    if any(inside(path, v) for v in volumes):
        return None
    return ("Resolve renders only into its Media Storage locations: add %s (or a folder above it) "
            "in Resolve → Preferences → System → Media Storage" % path)


def cmd_project_info(resolve, args):
    project = open_project(resolve, args["project"])
    pool = project.GetMediaPool()
    try:
        burn_ins = list(resolve.GetBurnInPresetList() or [])
    except Exception:
        burn_ins = []
    # The project's own Data Burn-In palette always counts (render setting
    # "Same as project"); GetBurnInPresetList only has the user's presets.
    burn_ins = ["Same as project"] + [b for b in burn_ins if b != "Same as project"]
    return {
        "burn_ins": burn_ins,
        "project": project.GetName(),
        "settings": project_settings(project),
        "bins": walk_bins(pool.GetRootFolder()),
        "timelines": [t.GetName() for t in timelines(project) if t],
        "formats": render_options(project),
        "volumes": storage_volumes(resolve),
        "timeline_settings": timeline_defaults(project),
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
    timeline, and optionally queues proxy renders (not started: the DIT
    starts them in Resolve). Returns what it did."""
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
        files = args.get("files")
        if files is not None:
            # The card's camera files, listed by Bartleby: no thumbnails, no
            # camera proxies, no sidecar files. Sequences as patterns.
            if not files:
                raise BridgeError("No camera clip in %s." % media, "empty")
            plain = [f for f in files if isinstance(f, str)]
            seqs = [f for f in files if isinstance(f, dict)]
            clips = (list(pool.ImportMedia(plain) or []) if plain else []) + \
                    (list(pool.ImportMedia(seqs) or []) if seqs else [])
        else:
            clips = resolve.GetMediaStorage().AddItemListToMediaPool([media]) or []
        imported = len(clips)
        if not clips:
            raise BridgeError("Resolve imported nothing from %s." % media, "empty")
    # On the timeline: the card's camera files.
    video = camera_files(clips, media)
    result = {"bin": args.get("bin", ""), "imported": imported, "reused": len(existing),
              "timeline": "", "jobs": [], "warnings": []}

    # Timeline: none, a new one, or appended to an existing one. Proxies are
    # rendered from it, so they need one: a new one when none was chosen.
    proxy = args.get("proxy") or {}
    tl_mode = args.get("timeline_mode", "none")
    if tl_mode == "none" and proxy.get("enabled") and video:
        tl_mode = "new"
    tl, items, whole = None, [], False
    if tl_mode == "new":
        name = unique_timeline_name(project, args.get("timeline_name") or "Timeline")
        pool.SetCurrentFolder(target)
        tl = pool.CreateEmptyTimeline(name)
        if not tl:
            raise BridgeError("Could not create the timeline %r." % name)
        result["warnings"] = ["timeline setting refused: " + r
                              for r in apply_timeline_settings(tl, args.get("timeline_settings") or {})]
        project.SetCurrentTimeline(tl)
        items = pool.AppendToTimeline(video) or []
        whole = True
    elif tl_mode == "existing":
        tl = next((t for t in timelines(project) if t and t.GetName() == args.get("timeline_name")), None)
        if not tl:
            raise BridgeError("Timeline not found: %s" % args.get("timeline_name"), "not_found")
        project.SetCurrentTimeline(tl)
        items = pool.AppendToTimeline(video) or []
    if tl:
        result["timeline"] = tl.GetName()

    if proxy.get("enabled"):
        if not video:
            result["warnings"].append("no video clip found for the proxies")
        elif not items:
            result["warnings"].append("the clips could not be placed on the timeline")
        else:
            result["jobs"], more = queue_proxies(resolve, project, tl, items, whole, video,
                                                               media, target, pool, proxy)
            result["warnings"] += more
    return result


CAMERA_PROXY_DIRS = {"sub", "proxy", "proxies", "thmbnl", "thumbnail", "thumbnails"}


def camera_files(clips, media):
    """The card's camera files: the video clips of the kind (extension +
    codec) with the most bytes — not stills, not the camera's own proxy or
    thumbnail folders. Sorted by file."""
    kinds = {}
    for c in clips:
        if is_still(c) or not is_video(c):
            continue
        path = clip_path(c)
        rel = os.path.relpath(os.path.dirname(path), media) if path else ""
        if any(part.lower() in CAMERA_PROXY_DIRS for part in rel.replace("\\", "/").split("/")):
            continue
        key = (os.path.splitext(path)[1].lower(), c.GetClipProperty("Video Codec") or "")
        try:
            size = os.path.getsize(path)
        except OSError:
            size = 1
        total, members = kinds.get(key, (0, []))
        kinds[key] = (total + size, members + [c])
    if not kinds:
        return []
    best = max(kinds.values(), key=lambda v: (v[0], len(v[1])))[1]
    return sorted(best, key=lambda c: clip_path(c) or c.GetName())


def timeline_size(settings_of):
    """(width, height) of a timeline or project (its GetSetting)."""
    try:
        return int(settings_of("timelineResolutionWidth")), int(settings_of("timelineResolutionHeight"))
    except (TypeError, ValueError):
        return 1920, 1080


def fps_text(fps):
    """25.0 → "25", 23.976 → "23.976": what SetSetting accepts."""
    try:
        f = float(fps)
    except (TypeError, ValueError):
        return ""
    return str(int(f)) if f == int(f) else ("%.3f" % f).rstrip("0")


# ── Timeline settings ─────────────────────────────────────────────────────────
# A new timeline keeps "Use project settings" unless the job chose its own
# (Format and Color tabs of the window). Resolve's API cannot list the valid
# values of a setting: timeline_options tries candidates on a scratch
# timeline (deleted at once) and keeps those Resolve takes.

FORMAT_KEYS = [
    "timelineResolutionWidth", "timelineResolutionHeight", "timelinePixelAspectRatio",
    "timelineFrameRate", "timelineInterlaceProcessing", "timelineInputResMismatchBehavior",
    "timelineOutputResMatchTimelineRes", "timelineOutputResolutionWidth", "timelineOutputResolutionHeight",
    "timelineOutputPixelAspectRatio", "timelineOutputResMismatchBehavior",
]
# In the order they depend on one another (the mode first).
COLOR_KEYS = [
    "colorScienceMode", "isAutoColorManage", "rcmPresetMode", "separateColorSpaceAndGamma",
    "acesVersion", "colorSpaceTimeline", "colorSpaceTimelineGamma", "timelineWorkingLuminanceMode",
    "colorSpaceOutput", "colorSpaceOutputGamma", "colorSpaceOutputGamutLimit", "inputDRT", "outputDRT",
    "useInverseDRT", "useCATransform", "useColorSpaceAwareGradingTools", "colorAcesODT",
    "colorAcesGamutCompressType", "imageResizingGamma", "graphicsWhiteLevel",
]
TIMELINE_KEYS = FORMAT_KEYS + COLOR_KEYS


def timeline_defaults(project):
    """The project's value of every timeline setting the window shows."""
    out = {}
    for k in TIMELINE_KEYS:
        v = project.GetSetting(k)
        out[k] = "" if v is None else str(v)
    return out


def apply_timeline_settings(tl, settings):
    """Custom settings for a new timeline: "Use project settings" off, then
    each value (format, then colour, in dependency order). Returns the
    settings Resolve refused."""
    if not settings:
        return []
    tl.SetSetting("useCustomSettings", "1")
    refused = []
    for k in TIMELINE_KEYS:
        v = settings.get(k)
        if v is None or v == "":
            continue
        if k == "timelineFrameRate":
            v = fps_text(str(v).replace(" DF", "")) + (" DF" if " DF" in str(v) else "")
        if not tl.SetSetting(k, str(v)):
            refused.append("%s = %s" % (k, v))
    return refused


# Candidates tried by timeline_options (Resolve keeps those it knows).
CANDIDATES = {
    "timelinePixelAspectRatio": ["square", "16_9", "4_3", "cinemascope", "16:9 anamorphic", "4:3 standard definition",
                                 "Cinemascope"],
    "timelineFrameRate": ["23.976", "24", "25", "29.97", "29.97 DF", "30", "47.952", "48", "50", "59.94",
                          "59.94 DF", "60", "72", "95.904", "96", "100", "119.88", "120"],
    "colorScienceMode": ["davinciYRGB", "davinciYRGBColorManagedv2", "acescct", "acescc"],
    "rcmPresetMode": ["SDR", "HDR", "Custom", "SDR Rec.709", "HDR Rec.2100 HLG", "HDR Rec.2100 ST2084",
                      "HDR P3-D65 ST2084"],
    "timelineWorkingLuminanceMode": ["SDR 100", "HDR 500", "HDR 1000", "HDR 2000", "HDR 3000", "HDR 4000",
                                     "HDR 10000", "Custom"],
    "inputDRT": ["None", "Clip", "Simple", "Luminance Mapping", "Saturation Preserving", "DaVinci"],
    "outputDRT": ["None", "Clip", "Simple", "Luminance Mapping", "Saturation Preserving", "DaVinci"],
    "acesVersion": ["aces_1.1", "aces_1.3", "aces_2.0"],
    "imageResizingGamma": ["Linear", "Log", "Gamma"],
    "graphicsWhiteLevel": ["100", "203", "300"],
}
# Colour spaces: one list when gamut and gamma go together, two when apart.
SPACES = [
    "Rec.709 (Scene)", "Rec.709 Gamma 2.4", "Rec.709 Gamma 2.2", "Rec.709-A", "Rec.2020 Gamma 2.4",
    "Rec.2100 HLG", "Rec.2100 HLG (Scene)", "Rec.2100 ST2084", "Rec.2100 ST2084 (1000 nits)",
    "P3-D65", "P3-D65 ST2084", "P3-D65 ST2084 (1000 nits)", "P3-D60", "P3-DCI", "sRGB",
    "DaVinci WG/Intermediate", "ACEScct", "ACEScc", "ACES (AP0) Linear", "ACES (AP1) Linear",
    "ARRI LogC3", "ARRI LogC4", "ARRI Wide Gamut 3/LogC3", "ARRI Wide Gamut 4/LogC4",
    "Blackmagic Design Wide Gamut Gen 5/Film Gen 5", "Canon Cinema Gamut/Canon Log 2",
    "Canon Cinema Gamut/Canon Log 3", "Panasonic V-Gamut/V-Log", "RED Wide Gamut RGB/Log3G10",
    "S-Gamut3/S-Log3", "S-Gamut3.Cine/S-Log3", "Linear",
]
GAMUTS = [
    "Rec.709", "Rec.2020", "P3-D65", "P3-D60", "P3-DCI", "sRGB", "DaVinci Wide Gamut", "ACES AP0", "ACES AP1",
    "ARRI Wide Gamut 3", "ARRI Wide Gamut 4", "Blackmagic Design Wide Gamut Gen 4/5", "Canon Cinema Gamut",
    "DJI D-Gamut", "Fujifilm F-Log Gamut", "Panasonic V-Gamut", "RED Wide Gamut RGB", "S-Gamut3",
    "S-Gamut3.Cine", "XYZ",
]
GAMMAS = [
    "Gamma 2.4", "Gamma 2.2", "Gamma 2.6", "Rec.709", "sRGB", "Linear", "Rec.2100 HLG", "Rec.2100 ST2084",
    "DaVinci Intermediate", "ACEScct", "ACEScc", "ARRI LogC3", "ARRI LogC4", "Blackmagic Design Film Gen 5",
    "Canon Log", "Canon Log 2", "Canon Log 3", "DJI D-Log", "Fujifilm F-Log", "Fujifilm F-Log2",
    "Panasonic V-Log", "RED Log3G10", "Sony S-Log3",
]
GAMUT_LIMITS = ["None", "Rec.709", "Rec.2020", "P3-D65", "P3-DCI", "P3-D60"]
ACES_ODTS = ["No Output Transform", "Rec.709", "Rec.709 (D60 sim.)", "Rec.2020", "Rec.2020 ST2084 (1000 nits)",
             "P3-D65", "P3-D65 ST2084 (1000 nits)", "P3-DCI", "P3-D60", "sRGB"]


def _accepts(tl, key, value):
    if not tl.SetSetting(key, value):
        return False
    got = tl.GetSetting(key)
    if key == "timelineFrameRate":
        return True
    return got is None or str(got) == str(value)


def _probe(tl, key, values, keep):
    ok = [v for v in values if _accepts(tl, key, v)]
    if keep not in (None, "") and str(keep) not in ok:
        ok.insert(0, str(keep))
    return ok


def cmd_timeline_options(resolve, args):
    """The values Resolve takes for each setting of the Format and Color tabs,
    tried on a scratch timeline that is deleted at once."""
    project = open_project(resolve, args["project"])
    proj = timeline_defaults(project)
    pool = project.GetMediaPool()
    pool.SetCurrentFolder(pool.GetRootFolder())
    tl = pool.CreateEmptyTimeline(unique_timeline_name(project, "Bartleby settings probe"))
    if not tl:
        # Nothing to try them on: the candidates as they are.
        out = {k: list(v) for k, v in CANDIDATES.items()}
        out.update(spaces=SPACES, gamuts=GAMUTS, gammas=GAMMAS, gamut_limits=GAMUT_LIMITS, aces_odts=ACES_ODTS,
                   checked=False)
        return out
    try:
        tl.SetSetting("useCustomSettings", "1")
        out = {k: _probe(tl, k, v, proj.get(k)) for k, v in CANDIDATES.items()
               if k not in ("rcmPresetMode", "acesVersion")}
        # Colour managed, by hand: spaces, together then apart.
        tl.SetSetting("colorScienceMode", "davinciYRGBColorManagedv2")
        tl.SetSetting("isAutoColorManage", "0")
        tl.SetSetting("separateColorSpaceAndGamma", "0")
        out["spaces"] = _probe(tl, "colorSpaceTimeline", SPACES, proj.get("colorSpaceTimeline"))
        out["gamut_limits"] = _probe(tl, "colorSpaceOutputGamutLimit", GAMUT_LIMITS, proj.get("colorSpaceOutputGamutLimit"))
        tl.SetSetting("separateColorSpaceAndGamma", "1")
        out["gamuts"] = _probe(tl, "colorSpaceTimeline", GAMUTS, None)
        out["gammas"] = _probe(tl, "colorSpaceTimelineGamma", GAMMAS, None)
        # Automatic colour management: its presets.
        tl.SetSetting("isAutoColorManage", "1")
        out["rcmPresetMode"] = _probe(tl, "rcmPresetMode", CANDIDATES["rcmPresetMode"], proj.get("rcmPresetMode"))
        # ACES.
        tl.SetSetting("colorScienceMode", "acescct")
        out["acesVersion"] = _probe(tl, "acesVersion", CANDIDATES["acesVersion"], proj.get("acesVersion"))
        out["aces_odts"] = _probe(tl, "colorAcesODT", ACES_ODTS, proj.get("colorAcesODT"))
        out["checked"] = True
        return out
    finally:
        pool.DeleteTimelines([tl])


def queue_proxies(resolve, project, tl, items, whole, clips, media, target, pool, proxy):
    """One render job: the whole timeline when Bartleby made it, else the
    range of the clips just added. Returns (jobs, warnings)."""
    out_dir = proxy.get("folder") or "Proxy"
    out_dir = out_dir if os.path.isabs(out_dir) else os.path.join(media, out_dir)
    refused = in_storage(out_dir, storage_volumes(resolve))
    if refused:
        return [], [refused]
    ext = proxy["ext"]
    if not project.SetCurrentRenderFormatAndCodec(ext, proxy["codec"]):
        raise BridgeError("Resolve refused the format %s / codec %s." % (ext, proxy["codec"]))
    project.SetCurrentTimeline(tl)
    project.SetCurrentRenderMode(0)   # Individual clips: source names and timecodes

    # The reel is what the conform matches: the file name when the camera gave none.
    for c in clips:
        if not (c.GetClipProperty("Reel Name") or "").strip():
            stem = os.path.splitext(os.path.basename(clip_path(c)) or c.GetName())[0]
            c.SetClipProperty("Reel Name", stem)
    os.makedirs(out_dir, exist_ok=True)
    # The proxies are the timeline's framing, scaled down.
    w, h = timeline_size(lambda k: tl.GetSetting(k))
    pw, ph = proxy_size(w, h, proxy.get("size", "hd"))
    settings = {"TargetDir": out_dir, "ExportVideo": True, "ExportAudio": True,
                "FormatWidth": pw, "FormatHeight": ph}
    if whole:
        settings["SelectAllFrames"] = True
    else:
        settings.update(SelectAllFrames=False, MarkIn=min(i.GetStart() for i in items),
                        MarkOut=max(i.GetEnd() for i in items) - 1)
    warnings = []
    burn = proxy.get("burn_in") or "None"
    if not project.SetRenderSettings(dict(settings, DataBurnIn=burn)):
        # Older Resolve without DataBurnIn, or a preset it does not know.
        if not project.SetRenderSettings(settings):
            return [], ["Resolve refused the render settings"]
        if burn != "None":
            warnings.append("data burn-in %r not applied" % burn)
    job = project.AddRenderJob()
    if not job:
        return [], warnings + ["Resolve refused the render job"]
    if proxy.get("ale"):
        card = (walk_path(pool, target) or [os.path.basename(media.rstrip("/\\"))])[-1]
        tl.Export(os.path.join(out_dir, card + ".ale"), resolve.EXPORT_ALE, resolve.EXPORT_NONE)
    return [{"id": job, "dir": out_dir, "clips": len(clips), "size": "%dx%d" % (pw, ph)}], warnings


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


COMMANDS = {
    "status": cmd_status,
    "projects": cmd_projects,
    "project_info": cmd_project_info,
    "timeline_options": cmd_timeline_options,
    "send": cmd_send,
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
