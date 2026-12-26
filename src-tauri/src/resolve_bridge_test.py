# Tests of resolve_bridge.py against a fake Resolve (no Resolve needed).
# Run: python3 src/resolve_bridge_test.py   (also run by `cargo test`).

import os
import shutil
import sys
import tempfile
import types
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import resolve_bridge as rb  # noqa: E402

_ids = [0]


def uid():
    _ids[0] += 1
    return "id%d" % _ids[0]


class Clip:
    def __init__(self, path, res="4096x2160", fps="24", kind="Video + Audio"):
        self.path, self.props, self.id, self.proxy = path, {"File Path": path, "Resolution": res, "FPS": fps, "Type": kind}, uid(), None
    def GetName(self): return os.path.basename(self.path)
    def GetClipProperty(self, k=None): return self.props.get(k, "") if k else dict(self.props)
    def SetClipProperty(self, k, v): self.props[k] = v; return True
    def GetUniqueId(self): return self.id
    def LinkProxyMedia(self, p): self.proxy = p; return True


class Folder:
    def __init__(self, name): self.name, self.subs, self.clips, self.id = name, [], [], uid()
    def GetName(self): return self.name
    def GetSubFolderList(self): return list(self.subs)
    def GetClipList(self): return list(self.clips)
    def GetUniqueId(self): return self.id


class Item:
    def __init__(self, clip, start, end): self.clip, self.start, self.end = clip, start, end
    def GetMediaPoolItem(self): return self.clip
    def GetStart(self, sub=False): return self.start
    def GetEnd(self, sub=False): return self.end


class Timeline:
    def __init__(self, name): self.name, self.items, self.settings, self.id = name, [], {}, uid()
    def GetName(self): return self.name
    def GetUniqueId(self): return self.id
    def SetSetting(self, k, v):
        if v in ("Nope", "Rec.709 Gamma 2.2"):
            return False
        self.settings[k] = v; return True
    def GetSetting(self, k=None):
        # Like Resolve: the project's values unless the timeline has its own.
        own = self.settings if self.settings.get("useCustomSettings") == "1" else {}
        base = {"timelineResolutionWidth": "3840", "timelineResolutionHeight": "2160", "timelineFrameRate": 24.0}
        return own.get(k, base.get(k)) if k else dict(base, **own)
    def Export(self, path, kind, sub):
        with open(path, "w") as f: f.write("ALE %s" % self.name)
        return kind == "ale"
    def add(self, clips):
        out = []
        for c in clips:
            start = self.items[-1].end if self.items else 86400
            it = Item(c, start, start + 100)
            self.items.append(it)
            out.append(it)
        return out


class Pool:
    def __init__(self, project): self.project, self.root, self.current = project, Folder("Master"), None
    def GetRootFolder(self): return self.root
    def AddSubFolder(self, parent, name): f = Folder(name); parent.subs.append(f); return f
    def SetCurrentFolder(self, f): self.current = f; return True
    def CreateTimelineFromClips(self, name, clips):
        t = Timeline(name); t.add(clips); self.project.tls.append(t); self.project.cur_tl = t; return t
    def CreateEmptyTimeline(self, name):
        t = Timeline(name); self.project.tls.append(t); self.project.cur_tl = t; return t
    def AppendToTimeline(self, clips): return self.project.cur_tl.add(clips)
    def ImportMedia(self, items):
        clips = []
        for it in items:
            if isinstance(it, dict):
                c = Clip(it["FilePath"].replace("%07d", "[%07d-%07d]" % (it["StartIndex"], it["EndIndex"])), res="4096x2160")
            else:
                c = Clip(it, res="4096x2160")
            clips.append(c)
        self.current.clips.extend(clips)
        self.project.imported = items
        return clips
    def DeleteTimelines(self, tls):
        self.project.tls = [t for t in self.project.tls if t not in tls]; return True


class Project:
    def __init__(self, name):
        self.name, self.tls, self.cur_tl, self.jobs, self.render, self.mode, self.started = name, [], None, {}, {}, None, False
        self.pool = Pool(self)
    def GetName(self): return self.name
    def GetMediaPool(self): return self.pool
    def GetSetting(self, k=None):
        s = {"timelineResolutionWidth": "3840", "timelineResolutionHeight": "2160", "timelineFrameRate": 24.0,
             "colorScienceMode": "davinciYRGBColorManagedv2", "isAutoColorManage": "0",
             "colorSpaceTimeline": "DaVinci WG/Intermediate"}
        return s.get(k) if k else s
    def GetTimelineCount(self): return len(self.tls)
    def GetTimelineByIndex(self, i): return self.tls[i - 1]
    def SetCurrentTimeline(self, t): self.cur_tl = t; return True
    def GetRenderFormats(self): return {"QuickTime": "mov", "MP4": "mp4"}
    def GetRenderCodecs(self, ext): return {"Apple ProRes 422 Proxy": "ProRes422Proxy"} if ext == "mov" else {"H.264": "H264"}
    def SetCurrentRenderFormatAndCodec(self, f, c): self.fmt = (f, c); return True
    def SetCurrentRenderMode(self, m): self.mode = m; return True
    def SetRenderSettings(self, s): self.render = dict(s); return True
    def AddRenderJob(self):
        j = uid(); self.jobs[j] = dict(self.render, timeline=self.cur_tl.name, status="Ready"); return j
    def StartRendering(self, ids, interactive=False): self.started = True; return True
    def GetRenderJobStatus(self, j): return {"JobStatus": self.jobs[j]["status"], "CompletionPercentage": 100}
    def IsRenderingInProgress(self): return False
    def DeleteRenderJob(self, j): return self.jobs.pop(j, None) is not None


class PM:
    def __init__(self):
        self.tree = {"projects": ["Untitled"], "folders": {"Films": {"projects": ["Le Grand Film"], "folders": {}}}}
        self.path, self.projects = [], {"Untitled": Project("Untitled"), "Le Grand Film": Project("Le Grand Film")}
        self.current = self.projects["Untitled"]
        self.saved = 0
    def node(self):
        n = self.tree
        for p in self.path: n = n["folders"][p]
        return n
    def GetCurrentProject(self): return self.current
    def GetProjectListInCurrentFolder(self): return list(self.node()["projects"])
    def GetFolderListInCurrentFolder(self): return list(self.node()["folders"])
    def OpenFolder(self, f):
        if f in self.node()["folders"]: self.path.append(f); return True
        return False
    def GotoParentFolder(self): self.path.pop(); return True
    def GotoRootFolder(self): self.path = []; return True
    def SaveProject(self): self.saved += 1; return True
    def LoadProject(self, name):
        if name in self.node()["projects"]: self.current = self.projects[name]; return self.current
        return None


class Resolve:
    def __init__(self, media):
        self.pm = PM()
        self.media = media
    EXPORT_ALE, EXPORT_NONE = "ale", "none"
    def GetProjectManager(self): return self.pm
    def GetBurnInPresetList(self): return ["Editorial TC + name"]
    def GetProductName(self): return "DaVinci Resolve Studio"
    def GetVersionString(self): return "21.1.0.17"
    def IsStudio(self): return True
    def GetCurrentPage(self): return "media"
    def GetMediaStorage(self):
        pool = self.pm.current.pool
        def add(paths):
            clips = [Clip(os.path.join(self.media, "A001C001.mxf")),
                     Clip(os.path.join(self.media, "A001C002.mxf")),
                     Clip(os.path.join(self.media, "A001C003.mxf"), res="1920x1080"),
                     Clip(os.path.join(self.media, "SUB", "A001C001S03.mp4"), res="1280x720"),
                     Clip(os.path.join(self.media, "A001.wav"), res="", kind="Audio"),
                     Clip(os.path.join(self.media, "Thmbnl", "A001C001T01.JPG"), res="1280x720", kind="Image fixe")]
            pool.current.clips.extend(clips)
            return clips
        return types.SimpleNamespace(AddItemListToMediaPool=add,
                                     GetMountedVolumeList=lambda: list(getattr(self, "volumes", [os.path.dirname(self.media)])))


class BridgeTest(unittest.TestCase):
    def setUp(self):
        self.media = tempfile.mkdtemp(prefix="bartleby-resolve-")
        self.r = Resolve(self.media)

    def tearDown(self):
        shutil.rmtree(self.media, ignore_errors=True)

    def call(self, cmd, **args):
        res = rb.handle({"cmd": cmd, "args": args}, self.r)
        self.assertTrue(res["ok"], res)
        return res["data"]

    def test_projects_and_info(self):
        self.assertEqual(self.call("projects")["projects"], ["Untitled", "Films/Le Grand Film"])
        info = self.call("project_info", project="Films/Le Grand Film")
        self.assertEqual(self.r.pm.current.name, "Le Grand Film")
        self.assertEqual(self.r.pm.saved, 1)   # the previous project was saved first
        self.assertEqual(info["settings"]["width"], "3840")
        self.assertIn("DaVinci YRGB Color Managed", info["settings"]["colour"])
        self.assertEqual(info["formats"][1]["codecs"][0]["name"], "ProRes422Proxy")
        bad = rb.handle({"cmd": "project_info", "args": {"project": "Nope/X"}}, self.r)
        self.assertEqual(bad["code"], "not_found")

    def test_send_timeline_proxies_finish(self):
        out = os.path.join(self.media, "EDIT DRIVE", "J03", "A001")
        self.r.pm.current = self.r.pm.projects["Le Grand Film"]
        p = self.r.pm.current
        self.assertEqual(self.call("project_info", project="Films/Le Grand Film")["burn_ins"],
                         ["Same as project", "Editorial TC + name"])
        sent = self.call("send", project="Films/Le Grand Film", media=self.media, bin="J03/A001",
                         timeline_mode="new", timeline_name="A001",
                         proxy={"enabled": True, "ext": "mov", "codec": "ProRes422Proxy", "size": "hd",
                                "folder": out, "ale": True, "burn_in": ""})
        self.assertEqual((sent["imported"], sent["timeline"]), (6, "A001"))
        self.assertEqual(rb.walk_bins(p.pool.root), ["J03", "J03/A001"])
        # One timeline with the camera files only: no audio, thumbnail or camera proxy;
        # it keeps "Use project settings".
        self.assertEqual([t.name for t in p.tls], ["A001"])
        tl = p.tls[0]
        self.assertEqual([os.path.basename(i.clip.path) for i in tl.items], ["A001C001.mxf", "A001C002.mxf", "A001C003.mxf"])
        self.assertEqual(tl.settings, {})
        # One job, the whole timeline, individual clips, into the chosen folder only.
        self.assertEqual(p.mode, 0)
        self.assertEqual([j["dir"] for j in sent["jobs"]], [out])
        (r,) = p.jobs.values()
        self.assertEqual((r["SelectAllFrames"], r["TargetDir"], r["FormatWidth"], r["FormatHeight"], r["DataBurnIn"]),
                         (True, out, 1920, 1080, "None"))
        self.assertEqual(r["timeline"], "A001")
        self.assertNotIn("CustomName", r)
        # Reel = file name when the camera gave none; one ALE for the card.
        self.assertEqual([i.clip.props.get("Reel Name") for i in tl.items], ["A001C001", "A001C002", "A001C003"])
        self.assertTrue(os.path.exists(os.path.join(out, "A001.ale")))
        # Queued, never started: the DIT renders from Resolve.
        self.assertEqual(r["status"], "Ready")
        self.assertFalse(p.started)
        self.assertEqual(sent["jobs"][0]["clips"], 3)

    def test_timeline_settings_chosen_by_the_job(self):
        self.r.pm.current = self.r.pm.projects["Le Grand Film"]
        p = self.r.pm.current
        self.assertEqual(self.call("project_info", project="Films/Le Grand Film")["timeline_settings"]["timelineResolutionWidth"], "3840")
        sent = self.call("send", project="Films/Le Grand Film", media=self.media, bin="A001", timeline_mode="new",
                         timeline_name="A001", timeline_settings={
                             "timelineResolutionWidth": "4096", "timelineResolutionHeight": "2160",
                             "timelineFrameRate": "25.0", "timelineInputResMismatchBehavior": "scaleToCrop",
                             "colorScienceMode": "davinciYRGBColorManagedv2", "colorSpaceTimeline": "Nope"},
                         proxy={"enabled": True, "ext": "mov", "codec": "ProRes422Proxy", "size": "half", "folder": "Proxy"})
        tl = p.tls[0]
        self.assertEqual((tl.settings["useCustomSettings"], tl.settings["timelineResolutionWidth"],
                          tl.settings["timelineFrameRate"], tl.settings["timelineInputResMismatchBehavior"]),
                         ("1", "4096", "25", "scaleToCrop"))
        # Refused by Resolve: said, not fatal.
        self.assertEqual(sent["warnings"], ["timeline setting refused: colorSpaceTimeline = Nope"])
        (r,) = p.jobs.values()
        self.assertEqual((r["FormatWidth"], r["FormatHeight"]), (2048, 1080))

    def test_timeline_options_probe(self):
        opts = self.call("timeline_options", project="Films/Le Grand Film")
        self.assertTrue(opts["checked"])
        self.assertIn("Rec.709 Gamma 2.4", opts["spaces"])
        self.assertNotIn("Rec.709 Gamma 2.2", opts["spaces"])     # refused by the fake
        self.assertEqual(self.r.pm.current.tls, [])               # the probe timeline is gone

    def test_existing_timeline_renders_the_added_range(self):
        self.r.pm.current = self.r.pm.projects["Le Grand Film"]
        p = self.r.pm.current
        old = p.pool.CreateEmptyTimeline("Day 1")
        old.add([Clip("/old/B001C001.mxf")])
        self.call("send", project="Films/Le Grand Film", media=self.media, bin="A001",
                  timeline_mode="existing", timeline_name="Day 1",
                  proxy={"enabled": True, "ext": "mov", "codec": "ProRes422Proxy", "size": "hd", "folder": "Proxy"})
        (r,) = p.jobs.values()
        self.assertEqual((r["SelectAllFrames"], r["MarkIn"], r["MarkOut"]), (False, 86500, 86799))

    def test_send_again_reuses_clips(self):
        self.r.pm.current = self.r.pm.projects["Le Grand Film"]
        sent = self.call("send", project="Films/Le Grand Film", media=self.media, bin="A001", timeline_mode="none",
                         proxy={"enabled": True, "ext": "mov", "codec": "ProRes422Proxy", "size": "quarter", "folder": "Proxy"})
        self.assertTrue(os.path.isdir(os.path.join(self.media, "Proxy")))
        self.assertEqual(len(sent["jobs"]), 1)
        # Sent again: the clips are reused, not imported twice.
        again = self.call("send", project="Films/Le Grand Film", media=self.media, bin="A001",
                          timeline_mode="new", timeline_name="A001")
        self.assertEqual((again["imported"], again["reused"]), (0, 6))

    def test_localised_resolve(self):
        # Resolve in French: "Vidéo + Audio", "3840 x 2160"; a clip without size takes the project's.
        self.assertTrue(rb.is_video(Clip("/a.mxf", res="3840 x 2160", kind="Vidéo + Audio")))
        self.assertTrue(rb.is_video(Clip("/b.mxf", res="", kind="Vidéo")))
        self.assertFalse(rb.is_video(Clip("/c.wav", res="", kind="Audio")))
        self.assertEqual(rb.clip_resolution(Clip("/a.mxf", res="3840 x 2160")), (3840, 2160))

    def test_proxy_warnings(self):
        self.r.pm.current = self.r.pm.projects["Le Grand Film"]
        p = self.r.pm.current
        p.AddRenderJob = lambda: ""   # Resolve refuses the job
        sent = self.call("send", project="Films/Le Grand Film", media=self.media, bin="A001", timeline_mode="none",
                         proxy={"enabled": True, "ext": "mov", "codec": "ProRes422Proxy", "size": "hd", "folder": "Proxy"})
        self.assertEqual(sent["jobs"], [])
        self.assertEqual(len(sent["warnings"]), 1)
        self.assertIn("refused the render job", sent["warnings"][0])

    def test_proxy_outside_media_storage(self):
        self.r.pm.current = self.r.pm.projects["Le Grand Film"]
        self.r.volumes = ["/elsewhere"]
        sent = self.call("send", project="Films/Le Grand Film", media=self.media, bin="A001", timeline_mode="none",
                         proxy={"enabled": True, "ext": "mov", "codec": "ProRes422Proxy", "size": "hd", "folder": "Proxy"})
        self.assertEqual(sent["jobs"], [])
        self.assertIn("Media Storage", sent["warnings"][0])
        self.assertIsNone(rb.in_storage("/run/media/me/DISK/Proxy", ["/run/media"]))

    def test_send_imports_only_the_listed_files(self):
        self.r.pm.current = self.r.pm.projects["Le Grand Film"]
        p = self.r.pm.current
        files = [os.path.join(self.media, "A001C001.mxf"),
                 {"FilePath": os.path.join(self.media, "A001C002", "A001C002.%07d.ari"), "StartIndex": 1, "EndIndex": 48}]
        sent = self.call("send", project="Films/Le Grand Film", media=self.media, bin="A001", timeline_mode="new",
                         timeline_name="A001", files=files)
        self.assertEqual(sent["imported"], 2)
        self.assertEqual(p.imported[0]["EndIndex"], 48)   # the sequence, as a pattern
        self.assertEqual(len(p.tls[0].items), 1)   # one kind of camera file on the timeline
        empty = rb.handle({"cmd": "send", "args": {"project": "Films/Le Grand Film", "media": self.media,
                                                   "bin": "B001", "files": []}}, self.r)
        self.assertEqual(empty["code"], "empty")

    def test_errors(self):
        res = rb.handle({"cmd": "send", "args": {"project": "Untitled", "media": "/nope"}}, self.r)
        self.assertEqual((res["ok"], res["code"]), (False, "not_found"))
        self.assertEqual(rb.handle({"cmd": "zzz"}, self.r)["ok"], False)
        self.assertEqual(rb.proxy_size(8192, 4320, "quarter"), (2048, 1080))
        self.assertEqual(rb.proxy_size(1280, 720, "hd"), (1280, 720))


if __name__ == "__main__":
    unittest.main()
