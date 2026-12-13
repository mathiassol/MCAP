"""Generate reference worlds with the real vanilla server, in any dimension.

Variant of tools/refworld.py that can force-load chunks in the Nether / End.

Usage: python -I crates/mcap-worldgen/tools/refworld_dims.py <version> <seed> <outdir> [area ...]
  area = "[dim:]cx0,cz0,cx1,cz1" chunk rectangle (inclusive, max 256 chunks),
         dim = overworld | the_nether | the_end (default overworld).
Env: BARE=<vanilla data root> PACK_FORMAT=48 to strip carvers/features (noise+surface only),
     WAIT=<seconds to let generation run> (default 90).
Region files land in <outdir>/world/region, world/DIM-1/region, world/DIM1/region.
"""
import json, os, subprocess, sys, time, urllib.request, threading

MANIFEST = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json"


def fetch_json(url):
    with urllib.request.urlopen(url) as r:
        return json.load(r)


def server_jar(version, cache):
    os.makedirs(cache, exist_ok=True)
    path = os.path.join(cache, f"server-{version}.jar")
    if os.path.exists(path):
        return path
    man = fetch_json(MANIFEST)
    v = next(v for v in man["versions"] if v["id"] == version)
    meta = fetch_json(v["url"])
    url = meta["downloads"]["server"]["url"]
    print("downloading", url, flush=True)
    urllib.request.urlretrieve(url, path)
    return path


def make_bare_pack(data_root, dst, fmt):
    src = os.path.join(data_root, "data", "minecraft", "worldgen", "biome")
    out = os.path.join(dst, "data", "minecraft", "worldgen", "biome")
    os.makedirs(out, exist_ok=True)
    for f in os.listdir(src):
        b = json.load(open(os.path.join(src, f)))
        b["carvers"] = {} if isinstance(b.get("carvers"), dict) else []
        b["features"] = []
        json.dump(b, open(os.path.join(out, f), "w"))
    meta = {"pack": {"description": "mcap bare", "pack_format": fmt,
                     "supported_formats": [0, 999], "min_format": 0, "max_format": 999}}
    json.dump(meta, open(os.path.join(dst, "pack.mcmeta"), "w"))


def main():
    version, seed, out = sys.argv[1], sys.argv[2], sys.argv[3]
    areas = sys.argv[4:] or ["-6,-6,5,5"]
    cache = os.path.join(os.path.dirname(os.path.abspath(out)), "_jars")
    jar = server_jar(version, cache)
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "eula.txt"), "w") as f:
        f.write("eula=true\n")
    bare = os.environ.get("BARE")
    with open(os.path.join(out, "server.properties"), "w") as f:
        f.write(f"level-seed={seed}\nonline-mode=false\nspawn-protection=0\nserver-port=0\n"
                "generate-structures=" + ("false" if bare else "true") + "\nsync-chunk-writes=false\nmax-tick-time=-1\n"
                "level-name=world\nview-distance=2\nsimulation-distance=2\n")
    if bare:
        make_bare_pack(bare, os.path.join(out, "world", "datapacks", "bare"), int(os.environ.get("PACK_FORMAT", "48")))
    java = os.environ.get("JAVA", "java")
    p = subprocess.Popen([java, "-Xmx4G", "-jar", os.path.abspath(jar), "--nogui"], cwd=out,
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    done = threading.Event()
    log = open(os.path.join(out, "run.log"), "w")

    def reader():
        for line in p.stdout:
            log.write(line); log.flush()
            if "Done (" in line:
                done.set()
    threading.Thread(target=reader, daemon=True).start()
    if not done.wait(600):
        p.kill(); sys.exit("server did not start")

    def cmd(c):
        p.stdin.write(c + "\n"); p.stdin.flush()
    cmd("gamerule spawnChunkRadius 0")
    for a in areas:
        dim = "overworld"
        if ":" in a:
            dim, a = a.split(":", 1)
        x0, z0, x1, z1 = map(int, a.split(","))
        cmd(f"execute in minecraft:{dim} run forceload add {x0*16} {z0*16} {x1*16+15} {z1*16+15}")
    time.sleep(float(os.environ.get("WAIT", "90")))
    cmd("save-all flush")
    time.sleep(10)
    cmd("stop")
    p.wait(120)
    print("ok", out)


if __name__ == "__main__":
    main()
