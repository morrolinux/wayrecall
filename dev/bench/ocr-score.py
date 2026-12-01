"""score.py truth.json output.txt: share of words read correctly."""
import sys,json,re,collections
gt=json.load(open(sys.argv[1])); out=open(sys.argv[2],encoding='utf8').read()
n=lambda s:re.findall(r'\S+',s)
g=collections.Counter(w for l in gt for w in n(l)); o=collections.Counter(n(out))
hit=sum((g&o).values()); acc=collections.Counter({w:c for w,c in g.items() if re.search('[àèéìòù€]',w)})
soft=lambda s:re.findall(r'\w{3,}',s.lower())
gs=collections.Counter(w for l in gt for w in soft(l)); os_=collections.Counter(soft(out))
print(f"words {hit/sum(g.values()):.1%}  accented {sum((acc&o).values())/max(1,sum(acc.values())):.1%}  search-words {sum((gs&os_).values())/sum(gs.values()):.1%}",[w for w in (gs-os_)][:8])
