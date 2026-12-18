import json,sys,math
a=json.load(open(sys.argv[1])); b=json.load(open(sys.argv[2]))
lim=int(sys.argv[3]) if len(sys.argv)>3 else 12
def walk(x,y,p,out):
    if type(x)!=type(y) and not (isinstance(x,(int,float)) and isinstance(y,(int,float)) and not isinstance(x,bool) and not isinstance(y,bool)):
        out.append(f"{p}: Typ {type(x).__name__} vs {type(y).__name__}"); return
    if isinstance(x,dict):
        kx,ky=list(x),list(y)
        if set(kx)!=set(ky): out.append(f"{p}: Schlüssel nur Node {sorted(set(kx)-set(ky))[:8]} nur Rust {sorted(set(ky)-set(kx))[:8]}")
        elif kx!=ky: out.append(f"{p}: Reihenfolge")
        for k in kx:
            if k in y: walk(x[k],y[k],p+'.'+k,out)
    elif isinstance(x,list):
        if len(x)!=len(y): out.append(f"{p}: Länge {len(x)} vs {len(y)}")
        for i,(u,v) in enumerate(zip(x,y)): walk(u,v,f"{p}[{i}]",out)
    elif isinstance(x,(int,float)) and not isinstance(x,bool):
        if x!=y: out.append(f"{p}: Zahl Δ={abs(x-y):.3g}")
    elif x!=y: out.append(f"{p}: Wert anders ({'Text' if isinstance(x,str) else type(x).__name__})")
for i,(u,v) in enumerate(zip(a,b)):
    out=[]; walk(u['body'],v['body'],'',out)
    if u['status']!=v['status']: out.insert(0,f"status {u['status']} vs {v['status']}")
    print(f"#{i} {u['fn']} {json.dumps(u['args'])}: {'GLEICH' if not out else str(len(out))+' Unterschiede'}")
    for o in out[:lim]: print('   ',o)
