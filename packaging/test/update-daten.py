# legt eine typische Kunden-Config an (künstliche Werte) bzw. vergleicht zwei Fassungen
import json,sys
def flach(o,p=""):
    if isinstance(o,dict):
        r={}
        for k,v in o.items(): r.update(flach(v,p+"."+k if p else k))
        return r or {p:{}}
    return {p:o}
if sys.argv[1]=="setzen":
    f=sys.argv[2]; c=json.load(open(f))
    def s(pfad,v):
        o=c; *w,l=pfad.split(".")
        for k in w: o=o.setdefault(k,{})
        o[l]=v
    s("manufacturer","victron"); s("setupCompleted",True); s("victron.host","127.0.0.1")
    s("userEnergyPricing.mode","fixed"); s("userEnergyPricing.fixedGrossImportCtKwh",31.7)
    s("schedule.timezone","Europe/Berlin"); s("vpn.enabled",False); s("eigenesFeld.vomKunden","bleibt")
    s("security.lanTrust","open"); s("optimizer.minSocPct",12)
    json.dump(c,open(f,"w"),indent=2)
else:
    a,b=(flach(json.load(open(x))) for x in sys.argv[2:4])
    geh=("token","password","secret","key","pass")
    z=lambda k,v: "***" if any(g in k.lower() for g in geh) else json.dumps(v,ensure_ascii=False)[:80]
    n=0
    for k in sorted(set(a)|set(b)):
        if a.get(k,"<fehlt>")!=b.get(k,"<fehlt>"): n+=1; print("     anders:",k,z(k,a.get(k,"<fehlt>")),"->",z(k,b.get(k,"<fehlt>")))
    print("ABWEICHUNGEN",n)
