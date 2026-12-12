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
    def SetSetting(self, k, v): self.settings[k] = v; return True
    def Export(self, path, kind, sub): open(path, "w").write("ALE %s" % self.name); return kind == "ale"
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
    def DeleteTimelines(self, tls):
        self.project.tls = [t for t in self.project.tls if t not in tls]; return True


class Project:
    def __init__(self, name):
        self.name, self.tls, self.cur_tl, self.jobs, self.render, self.mode = name, [], None, {}, {}, None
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
    def StartRendering(self, ids, interactive=False):
        # Individual clips: one file per clip of the job's timeline, source name.
        for j in ids:
            r = self.jobs[j]
            r["status"] = "Complete"
            tl = next(t for t in self.tls if t.name == r["timeline"])
            for it in tl.items:
                stem = os.path.splitext(os.path.basename(it.clip.path))[0]
                open(os.path.join(r["TargetDir"], stem + "." + self.fmt[0]), "w").close()
        return True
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
                     Clip(os.path.join(self.media, "sub", "A001C001.mxf"), res="1920x1080", fps="25"),
                     Clip(os.path.join(self.media, "A001.wav"), res="", kind="Audio")]
            pool.current.clips.extend(clips)
            return clips
        return types.SimpleNamespace(AddItemListToMediaPool=add)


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
        self.assertEqual(self.call("project_info", project="Films/Le Grand Film")["burn_ins"], ["Editorial TC + name"])
        sent = self.call("send", project="Films/Le Grand Film", media=self.media, bin="J03/A001",
                         timeline_mode="new", timeline_name="A001",
                         proxy={"enabled": True, "ext": "mov", "codec": "ProRes422Proxy", "size": "hd",
                                "folder": out, "ale": True, "burn_in": ""})
        self.assertEqual((sent["imported"], sent["timeline"]), (4, "A001"))
        self.assertEqual(rb.walk_bins(p.pool.root), ["J03", "J03/A001"])
        # Proxy timelines named after the card, kept in its bin.
        self.assertEqual(sorted(sent["proxy_timelines"]),
                         ["A001 proxies — 4096x2160 24 fps", "A001 proxies — sub 1920x1080 25 fps"])
        # Card root and its "sub" folder: two jobs, individual clips, the
        # card's folders mirrored, HD keeping the aspect, no burn-in.
        self.assertEqual(p.mode, 0)
        self.assertEqual(sorted(j["dir"] for j in sent["jobs"]), [out, os.path.join(out, "sub")])
        sizes = sorted((r["FormatWidth"], r["FormatHeight"], r["DataBurnIn"]) for r in p.jobs.values())
        self.assertEqual(sizes, [(1920, 1012, "None"), (1920, 1080, "None")])
        self.assertTrue(all(r["SelectAllFrames"] and "CustomName" not in r for r in p.jobs.values()))
        # Reel = file name when the camera gave none; ALE next to the proxies.
        clips = p.pool.root.subs[0].subs[0].clips
        self.assertEqual([c.props.get("Reel Name") for c in clips if c.props["Type"] != "Audio"],
                         ["A001C001", "A001C002", "A001C001"])
        self.assertTrue(os.path.exists(os.path.join(out, os.path.basename(self.media) + ".ale")))
        self.assertTrue(os.path.exists(os.path.join(out, "sub", "sub.ale")))
        st = self.call("render_status", project="Films/Le Grand Film", jobs=[j["id"] for j in sent["jobs"]])
        self.assertTrue(st["finished"])
        # Not linked unless asked; work timelines and jobs removed.
        done = self.call("finish", project="Films/Le Grand Film", jobs=sent["jobs"], link=False)
        self.assertEqual(done, {"rendered": 3, "linked": 0, "missing": [], "renamed": []})
        self.assertEqual(sorted(t.name for t in p.tls), ["A001"] + sorted(sent["proxy_timelines"]))
        self.assertEqual(p.jobs, {})
        self.assertTrue(os.path.exists(os.path.join(out, "sub", "A001C001.mov")))
        self.assertIsNone(clips[0].proxy)

    def test_finish_links_and_reports_names(self):
        self.r.pm.current = self.r.pm.projects["Le Grand Film"]
        sent = self.call("send", project="Films/Le Grand Film", media=self.media, bin="A001", timeline_mode="none",
                         proxy={"enabled": True, "ext": "mov", "codec": "ProRes422Proxy", "size": "quarter", "folder": "Proxy"})
        # Resolve named one file its own way: reported, and that one is missing.
        job = next(j for j in sent["jobs"] if j["dir"].endswith("Proxy"))
        os.rename(os.path.join(job["dir"], "A001C002.mov"), os.path.join(job["dir"], "A001C002_V1-0001.mov"))
        done = self.call("finish", project="Films/Le Grand Film", jobs=sent["jobs"], link=True)
        self.assertEqual((done["rendered"], done["linked"], done["missing"], done["renamed"]),
                         (2, 2, ["A001C002.mov"], ["A001C002_V1-0001.mov"]))
        # Sent again: the clips are reused, not imported twice.
        again = self.call("send", project="Films/Le Grand Film", media=self.media, bin="A001",
                          timeline_mode="new", timeline_name="A001")
        self.assertEqual((again["imported"], again["reused"]), (0, 4))

    def test_errors(self):
        res = rb.handle({"cmd": "send", "args": {"project": "Untitled", "media": "/nope"}}, self.r)
        self.assertEqual((res["ok"], res["code"]), (False, "not_found"))
        self.assertEqual(rb.handle({"cmd": "zzz"}, self.r)["ok"], False)
        self.assertEqual(rb.proxy_size(8192, 4320, "quarter"), (2048, 1080))
        self.assertEqual(rb.proxy_size(1280, 720, "hd"), (1280, 720))


if __name__ == "__main__":
    unittest.main()
