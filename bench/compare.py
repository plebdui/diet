# usage: compare.py baseline.csv new.csv
# Prints mean and p95 per metric, percent change, and whether the change exceeds 2 x pooled stdev.
import csv, statistics, sys

def load(path):
    with open(path) as f:
        return list(csv.DictReader(f))

def p95(xs):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(round(0.95 * (len(xs) - 1))))]

def stats(rows, key):
    return [float(r[key]) for r in rows]

def main():
    a, b = load(sys.argv[1]), load(sys.argv[2])
    print(f"{'metric':<14}{'base mean':>12}{'new mean':>12}{'change':>10}{'base p95':>12}{'new p95':>12}  significant")
    for key in ["prefill_ms", "gen_ms", "gen_tps", "total_ms"]:
        xa, xb = stats(a, key), stats(b, key)
        ma, mb = statistics.mean(xa), statistics.mean(xb)
        pct = (mb - ma) / ma * 100 if ma else 0.0
        pooled = ((statistics.pstdev(xa) ** 2 + statistics.pstdev(xb) ** 2) / 2) ** 0.5
        sig = "yes" if abs(mb - ma) > 2 * pooled else "no"
        print(f"{key:<14}{ma:>12.1f}{mb:>12.1f}{pct:>9.1f}%{p95(xa):>12.1f}{p95(xb):>12.1f}  {sig}")

if __name__ == "__main__":
    main()
