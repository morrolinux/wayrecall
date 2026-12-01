"""Synthetic 1080p screenshots with their text: img/{light,dark,small}.{png,json}. Needs DejaVu fonts."""
import random,json,glob,os
os.makedirs("img",exist_ok=True)
from PIL import Image,ImageDraw,ImageFont
random.seed(7)
W="""perché però così città università è già più può verrà lunedì martedì venerdì virtù attività qualità il progetto cifra ogni schermata con una chiave pubblica e la ricerca avviene in locale senza inviare dati riunione alle 15:30 con fornitore fattura n. 2026/0412 totale € 1.250,00 IVA 22% scadenza 31/12/2026 indirizzo mario.rossi@example.com telefono +39 02 1234567 documento bozza revisione finale approvata L'utente un'attività dell'archivio nell'ultima settimana abbiamo corretto tre errori nel servizio di backup systemctl restart sudo journalctl errore timeout connessione rifiutata porta 8443 server database""".split()
CODE=["fn main() -> Result<()> {","let mut retention = Retention::default();","if entry.day < cutoff && !expired.covers(&entry) {","git commit -m \"Corregge l'avvio\" --amend","podman run --rm -it fedora:44 bash","for i in range(0, 10): print(f\"{i:02d}\")","drwxr-xr-x. 2 morro morro 4096 dic  1 14:38 packs","https://github.com/example/repo/issues/1313","ERROR 2026-12-01T14:38:02Z connection refused (os error 111)","export PATH=\"$HOME/.local/bin:$PATH\""]
def font(p,s): return ImageFont.truetype(p,s)
SANS=sorted(glob.glob('/usr/share/fonts/**/*NotoSans*.ttf',recursive=True)+glob.glob('/usr/share/fonts/**/Cantarell*.otf',recursive=True)+glob.glob('/usr/share/fonts/**/DejaVuSans.ttf',recursive=True))
MONO=sorted(glob.glob('/usr/share/fonts/**/*Mono*.ttf',recursive=True))
print(SANS[:3],MONO[:2])
S=next(x for x in SANS if 'DejaVuSans.ttf' in x or 'NotoSans[' in x or 'NotoSans-Regular' in x); M=next(x for x in MONO if 'DejaVuSansMono.ttf' in x or 'Regular' in x or '[' in x)
for name,bg,fg,size in (('light',(255,255,255),(30,30,30),15),('dark',(30,30,36),(220,220,220),15),('small',(250,250,250),(50,50,50),12)):
    im=Image.new('RGB',(1920,1080),bg);d=ImageDraw.Draw(im);lines=[]
    for col,(x,f,kind) in enumerate(((30,font(S,size),'t'),(680,font(S,size),'t'),(1330,font(M,size-1),'c'))):
        y=20
        d.rectangle((x-20,0,x-18,1080),fill=(128,128,128))
        while y<1040:
            if kind=='t':
                t=''
                while True:
                    w=random.choice(W)
                    if d.textlength(t+' '+w,font=f)>590: break
                    t=(t+' '+w).strip()
            else:
                t=random.choice(CODE)
                while d.textlength(t,font=f)>570: t=t[:-1]
                t=t.rstrip()
            d.text((x,y),t,font=f,fill=fg); lines.append(t); y+=int(size*1.9)
    im.save(f'img/{name}.png'); json.dump(lines,open(f'img/{name}.json','w'))
