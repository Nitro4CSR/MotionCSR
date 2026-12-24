"""Compare two optimizer result files line by line (value, tune, launch, controls, stages)."""
import json, sys

def rows(path):
    out = []
    for line in open(path, encoding="utf-8-sig"):
        if line.strip():
            r = json.loads(line)
            out.append(r.get("result", r))
    return out

pc, phone = rows(sys.argv[1]), rows(sys.argv[2])
keys = ("value", "tune", "launch", "controls", "stages")
same = 0
t_pc = t_phone = 0.0
print(f"{'#':>2}  {'car':<40} {'goal':<20} {'PC s':>7} {'phone s':>8}  result")
for i, (a, b) in enumerate(zip(pc, phone), 1):
    ok = all(a.get(k) == b.get(k) for k in keys)
    same += ok
    sa, sb = a.get("sec") or 0, b.get("sec") or 0
    t_pc += sa
    t_phone += sb
    diff = "" if ok else " DIFFERENT: " + ", ".join(k for k in keys if a.get(k) != b.get(k))
    print(f"{i:>2}  {str(a.get('car'))[:40]:<40} {str(a.get('goal')):<20} {sa:>7.2f} {sb:>8.2f}  {'identical' if ok else ''}{diff}")
print(f"\n{same} of {len(pc)} identical (lines: PC {len(pc)}, phone {len(phone)})")
if t_pc:
    print(f"optimizer time: PC {t_pc:.1f} s, phone {t_phone:.1f} s ({t_phone / t_pc:.1f}x)")
