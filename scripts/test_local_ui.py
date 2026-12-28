"""macOS integration with the dedicated app built from test_au_host.swift."""
import json
import os
import resource
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager

@contextmanager
def process(args):
    p = subprocess.Popen(args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,text=True)
    try:
        yield p
    finally:
        if p.poll() is None:
            p.terminate()
            try:
                p.wait(3)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()

def read(p, timeout=16):
    if not select.select([p.stdout],[],[],timeout)[0]:
        raise TimeoutError("worker deadline")
    line = p.stdout.readline()
    if not line:
        raise RuntimeError(f"exited {p.poll()}")
    return line.strip()

def probe(host, binary, name):
    with tempfile.TemporaryDirectory() as folder, process([host,name]) as app:
        first = read(app,30)
        while not first.startswith(("READY","AU ","Not registered","Unavailable")):
            first = app.stdout.readline().strip()
            if not first and app.poll() is not None:
                raise RuntimeError("Host exited")
        print(name, first, flush=True)
        if not first.startswith("READY"):
            first = app.stdout.readline().strip()
            while first and not first.startswith(("READY","No custom editor")):
                first = app.stdout.readline().strip()
        assert first.startswith("READY"),first
        time.sleep(2 if name=="soothe3" else .45)
        with process([binary,str(app.pid),folder]) as worker:
            def call(w,*ops,raw=None):
                req = {"steps":[["window",str(w)]]+(raw or [["local",json.dumps(op)] for op in ops]), "speed":"instant"}
                t=time.monotonic()
                worker.stdin.write(json.dumps(req)+"\n")
                worker.stdin.flush()
                r=json.loads(read(worker))
                elapsed = round((time.monotonic()-t)*1000,1)
                print(elapsed, "ms",str(r)[:180],flush=True)
                if os.getenv("CGRX_BENCH"):
                    rss = subprocess.check_output(["ps","-o","rss=","-p",str(worker.pid)],text=True)
                    with open(os.environ["CGRX_BENCH"],"a") as log:
                        print(json.dumps([name,ops or raw,elapsed,int(rss),r]), file=log)
                return r
            w=first.split()[1]
            if os.getenv("CGRX_BENCH_LEGACY") == "1":
                assert first.endswith("Parameters")
                assert "refs" in call(w,raw=[["refs"]])
                return
            if name=="geometry":
                h=call(w,dict(op="analyzeRegion"))["local"][0]["region"][3]-100
                kinds=["knob","fader","button","indicator","eq"]
                requests=[dict(op="analyzeRegion",kind=k,region=[i*100,h,100,100]) for i,k in enumerate(kinds)]
                v=[r["feature"] for r in call(w,*requests)["local"]]
                assert min(v[0]["degrees"],360-v[0]["degrees"]) <= 5, v
                assert abs(v[1]["position"]-.25)<.04, v
                assert v[2]["lit"] and not v[3]["lit"],v
                assert all(47<=y<=53 for y in v[4]["y"]),v
                return
            if name=="secure":
                assert "secure" in call(w,dict(op="analyzeRegion"))["error"].lower()
                return
            if name=="large":
                assert "error" in call(w,dict(op="diff",names=["missing"]))
            ax=call(w,dict(op="readParameters",limit=10))
            assert "local" in ax, ax.get("error")
            if name=="large":
                assert ax["local"][0]["total"] >= 8200
                names=["Gain 0","Gain 4125","Gain 8249"]
                assert call(w,dict(op="readParameters",names=names))["local"]==[dict(zip(names,[0,4125,8249]))]
                delta=dict(op="diff",names=names[::-1])
                assert call(w,delta)["local"]==[{}]
                stats=call(w,dict(op="inspect",profile=True))["local"][0]
                assert stats["cacheHits"]>0 and stats["scans"]>0 and stats["peakRSSBytes"]>0
                assert stats["operations"]["diff"]["p99Ms"]>=stats["operations"]["diff"]["p95Ms"]
                mapped=call(w,dict(op="inspect",map=True,query="gain 8249"))["local"][0]
                assert mapped["total"]==1 and mapped["items"][0]["name"]=="Gain 8249"
                assert "value" not in mapped["items"][0] and "box" not in mapped["items"][0]
                assert call(w,dict(op="readParameters",names=names,playback=True))["local"][0]["Gain 0"]==0
                assert "error" in call(w,dict(op="readParameters",names=["missing"],playback=True))
                assert "error" in call(w,dict(op="diff",names=names[:1]),dict(op="diff",names=["missing"]))
                assert call(w,delta)["local"]==[{}]  # Failed batches cannot consume changes.
                assert call(w,dict(op="diff",names=names[:1]))["local"]==[{"Gain 0":0}]
                assert call(w,dict(op="diff",names=names[:1],fresh=True))["local"]==[{"Gain 0":0}]
                for bad in [[], names[:1]*2, ["Gain 0","missing"], [f"Gain {i}" for i in range(17)]]:
                    assert "error" in call(w,dict(op="readParameters",names=bad))
                assert "error" in call(w,dict(op="readParameters",scope="toolbar",names=["Gain 0"]))
                assert "error" in call(w,dict(op="setParameter",scope="toolbar",name="Gain 0",value=1))
                assert call(w,dict(op="readParameters",name="Gain 8249"))["local"][0]["items"][0]["value"]==8249
                assert call(w,dict(op="readParameters",fresh=True,name="Gain 8249"))["local"][0]["items"][0]["value"]==8249
                return
            if name=="fixture":
                assert not call(w,dict(op="diff",limit=10))["local"][0]["items"]
                result=call(w,dict(op="setParameter",name="Gain 0",value=-4),
                            dict(op="verify",name="Gain 0",value=-4),dict(op="undoParameter"))
                assert result["local"][-1]["value"]==-6
                read_gain=dict(op="readParameters",names=["Gain 0"])
                values=call(w,read_gain,dict(op="setParameter",name="Gain 0",value=-4),
                            read_gain,dict(op="undoParameter"),read_gain)["local"]
                assert values[::2]==[{"Gain 0":-6},{"Gain 0":-4},{"Gain 0":-6}]
                delta=dict(op="diff",names=["Gain 0"])
                changes=call(w,delta,dict(op="setParameter",name="Gain 0",value=-4),
                             delta,delta,dict(op="undoParameter"),delta)["local"]
                assert [changes[i] for i in (0,2,3,5)]==[{},{"Gain 0":-4},{},{"Gain 0":-6}]
                assert "error" in call(w,dict(op="setParameter",name="Gain 0",value=200))
                vision=call(w,dict(op="analyzeRegion"))
                assert "440" in str(vision["local"])
                readings=[(m["value"],m["unit"]) for word in vision["local"][0]["items"] for m in word.get("measurements",[])]
                assert (-6,"dB") in readings and (440,"Hz") in readings and (75,"%") in readings,readings
                assert not call(w,dict(op="analyzeRegion"))["local"][0]["changed"]
                profile = dict(plugin="Fixture",version="1",scale=1,name="Gain")
                learned=call(w,dict(op="learnWindow",kind="fader",region=[10,90,380,28],
                                    anchor=[34,62],**profile))
                assert learned["local"][0]["learned"]
                assert "position" in call(w,dict(op="readParameters",**profile))["local"][0]
                assert "error" in call(w,dict(op="readParameters",**{**profile,"scale":2}))
                numeric=dict(plugin="Fixture",version="1",scale=1,name="Frequency")
                calibrated=call(w,dict(op="learnWindow",kind="knob",region=[157,46,87,33],
                                       anchor=[34,62],samples=[[-10,430],[0,440],[10,450]],**numeric))
                assert calibrated["local"][0]["perPixel"]==1
                assert call(w,dict(op="verify",value=440,**numeric))["local"][0]["verified"]
                for kind in ["button","switch","knob","indicator","fader","eq"]:
                    assert "feature" in call(w,dict(op="analyzeRegion",region=[10,90,120,28],kind=kind))["local"][0]
                return
            params=[]
            if first.endswith("Parameters"):
                call(w,raw=[["refs"]])
                assert not call(w,dict(op="diff",limit=10))["local"][0]["items"]
                params=ax["local"][0]["items"]
                if params:
                    p=next((x for x in params if x.get("max",0)-x.get("min",0)>1 and
                            x["min"] <= x.get("value",0) <= x["max"]),params[0])
                    call(w,dict(op="findControl",name=p["name"]))
                    assert call(w,dict(op="verify",name=p["name"],value=p["value"]))["local"][0]["verified"]
                    if name=="Pro-Q 4":
                        expected={item["name"]:item["value"] for item in params[:4]}
                        assert len(expected)==4
                        assert call(w,dict(op="readParameters",names=list(expected)))["local"]==[expected]
                        assert call(w,dict(op="diff",names=list(expected)))["local"]==[{}]
                        result=call(w,dict(op="setParameter",name="Gain Scale",value=.9),
                                    dict(op="verify",name="Gain Scale",value=.9),dict(op="undoParameter"))
                        assert result["local"][1]["verified"] and result["local"][2]["value"]==1
                        group=dict(op="setParameter",windowTitle="Parameters",values={"Gain Scale":.9,"Output Pan":.1})
                        assert "error" in call(w,{**group,"windowTitle":"Wrong"})
                        assert "error" in call(w,{**group,"values":{"Gain Scale":.9,"Output Pan":99999}})
                        assert call(w,dict(op="readParameters",names=list(expected)))["local"]==[expected]
                        changed=call(w,group)["local"][0]
                        assert changed["verified"] and changed["changed"]==2
                        assert call(w,dict(op="undoParameter"))["local"][0]["restored"]==2
                        assert call(w,dict(op="readParameters",names=list(expected)))["local"]==[expected]
                other=read(app,10)
                while not other.startswith(("READY","No custom editor")):
                    other=read(app,10)
                assert other.startswith("READY"),other
                w=other.split()[1]
            time.sleep(.8)
            assert "local" in call(w,dict(op="inspect",limit=5))
            scan=call(w,dict(op="analyzeRegion",limit=10))
            assert scan["local"][0]["total"] > 0
            assert "local" in call(w,dict(op="analyzeRegion",limit=10,delta=True))
            if params:
                assert "local" in call(w,dict(op="analyzeRegion",name=params[0]["name"],delta=False))

if __name__=="__main__":
    failures=[]
    for name in sys.argv[3:]:
        try:
            probe(sys.argv[1],sys.argv[2],name)
        except Exception as error:
            print("FAILED",name,repr(error),flush=True)
            failures.append(name)
    usage=resource.getrusage(resource.RUSAGE_CHILDREN)
    print("Child CPU seconds",usage.ru_utime+usage.ru_stime)
    assert not failures,failures
