# Archivio cifrato e storage: progetto

Stato: **approvato** il 1 dicembre 2026. Rivisto lo stesso giorno: storage S3 al posto di un server proprio.
Decisioni: sezione 12.

## 1. Requisiti

Stabiliti dal proprietario:

1. Uso solo locale completo, senza altro.
2. Storage remoto facoltativo, cifratura end-to-end. Ci va tutto: schermate, trascrizioni, audio.
3. Massima sicurezza anche contro lo storage: si legge da un programma installato, mai da una pagina web altrui.
4. Più PC registrano; il proprietario cerca su tutti insieme, con **una sola passphrase**.
5. Passphrase lunga generata, più chiave di recupero.
6. Retention automatica.
7. Nessun server proprio: uno storage di scrittura (S3 o cartella) e uno o più in lettura. S3 in casa (Garage) o in cloud. I permessi del bucket sono una scelta dell'utente.
8. Elaborazioni (OCR, trascrizione) solo locali.

Principio: **un solo formato**. Senza S3 la cartella locale è l'archivio; con S3 è un buffer di invio. Il daemon non sa leggere ciò che scrive.

## 2. Scrivere e leggere

| Operazione | Chiavi necessarie | Sblocco |
|---|---|---|
| Registrare e cifrare | pubbliche del PC | **nessuno** |
| Caricare su S3 | credenziali S3 di scrittura | **nessuno** |
| Cercare e guardare la cronologia di questo PC | lettura del PC | passphrase (in seguito anche portachiavi o TPM) |
| Cercare su tutti i PC | account | passphrase o chiave di recupero |
| Aggiungere o revocare un PC | firma dell'account | passphrase o chiave di recupero |

Lo sblocco del singolo PC serve quindi **solo a leggere**. Registrazione e caricamento partono all'avvio della sessione e non chiedono nulla.

## 3. Modello delle minacce

| Scenario | Esito |
|---|---|
| S3 letto da altri | contenuti protetti; visibili i metadati (sotto) |
| Storage che modifica o inventa dati | rilevato: le firme non tornano |
| Storage che cancella o nasconde dati | **non impedito**; rilevato dalla catena dei manifest se il buco è nel mezzo, o se il lettore ha già visto uno stato più recente |
| Disco del PC rubato, spento | protetto dalla cifratura, se la chiave di lettura non è ricavabile dal disco (vedi 4.3) |
| Malware con l'utente del PC, durante l'uso | **non protetto**: vede già lo schermo. Non ottiene la cronologia degli altri PC finché l'account resta bloccato |
| Chi modifica i file della cartella locale (anche a PC spento) e poi la restituisce | **non protetto** per il futuro: può sostituire le chiavi pubbliche, e il daemon cifrerebbe verso le sue. Lo sblocco se ne accorge, ma dopo |
| Malware presente mentre l'account è sbloccato | **non protetto**: legge tutto |
| PC che registra compromesso | non rilegge lo storico. Può aggiungere dati falsi a proprio nome e, **se le credenziali S3 lo permettono, cancellare o sovrascrivere** ciò che c'è nel suo bucket (8.2) |
| Passphrase rubata insieme al blocco cifrato dell'account | legge tutto, anche in futuro, finché non si ruota l'account |
| Perdita di passphrase **e** chiave di recupero | i dati non sono recuperabili |
| Programma o aggiornamento malevolo | **non protetto**: servono rilasci firmati |

"Zero trust" vale quindi per **riservatezza e integrità**, non per **disponibilità** e **metadati**. Lo storage vede: numero di PC, orari e volumi di caricamento, indirizzi IP, tipo e giorno di ogni blocco. Un S3 in cloud non può leggere, ma può perdere o cancellare tutto: serve un backup altrove (8.4).

## 4. Chiavi

```
passphrase ─Argon2id─┐
chiave FIDO2 + PIN ──┼─▶ segreto account (32 byte casuali)
chiave di recupero ──┘        ├─HKDF─▶ lettura account  (cifratura)
                              └─HKDF─▶ firma account    (Ed25519)

lettura account ──cifra──▶ lettura PC ──cifra──▶ chiave mensile ──▶ record
firma account ──certifica──▶ firma PC ──firma──▶ manifest
```

### 4.1 Account
- Segreto di 32 byte, generato una volta. È conservato solo cifrato: sotto la passphrase, sotto la chiave di recupero e sotto ogni chiave di sicurezza aggiunta.
- Passphrase: 7 parole da una lista di 7776, circa 90 bit, sempre generata. Argon2id con parametri scritti nel file: oggi 256 MiB, 3 passaggi, 4 corsie, che sono anche il minimo accettato. Il valore non è stato scelto misurando.
- Chiave di recupero: 256 bit casuali, stampata una volta con un codice di controllo.
- Chiavi di sicurezza FIDO2 (YubiKey e simili), facoltative e quante si vuole: ognuna è un'altra copia cifrata del segreto, sotto HKDF dei 32 byte che la chiave dà con l'estensione `hmac-secret` per una sua credenziale e un sale. Il sale è uno per account, così un solo tocco trova quale chiave è inserita; non è segreto. La credenziale non è residente (non occupa posto sulla chiave): il suo id sta nel file dell'account. **Il PIN è obbligatorio**: la chiave deve averne uno, ogni sblocco lo usa (quindi sempre il segreto "con verifica dell'utente") e, dove la chiave lo sa fare, la credenziale è creata con `credProtect` livello 3, che la chiave rifiuta senza PIN. Chi ruba la chiave e una copia del file deve anche conoscere il PIN, che la chiave blocca dopo 8 errori. libfido2 è caricata solo quando serve (`dlopen`), così i programmi girano anche senza. Togliere una chiave vale come cambiare la passphrase: le copie vecchie del file si aprono ancora con essa.
- Cambiare la passphrase riscrive solo il blocco cifrato. Chi ha già copiato quello vecchio può ancora aprirlo con la vecchia passphrase: se è compromessa va **ruotato l'account**, che protegge i dati nuovi e non quelli già copiati.

### 4.2 PC
- **Firma PC** (Ed25519): firma i manifest. Deve funzionare senza sblocco, quindi sta in un file 0600 (o nel TPM). Chi la ruba può scrivere dati falsi, non leggere.
- **Lettura PC**: la parte privata viene cifrata verso l'account e conservata così; in seguito, facoltativamente, anche nel portachiavi o nel TPM. Il daemon usa solo la parte pubblica.
- **Chiave mensile**: il daemon la genera, cifra la parte privata verso la lettura PC, salva e rilegge il file **prima** di usarla, poi scarta la privata. Se quel file si perde, il mese è illeggibile: per questo va sempre caricato prima dei dati e tenuto in doppia copia.

La chiave mensile permette di condividere o dismettere un periodo. Distruggerla equivale a una cancellazione solo se spariscono tutte le copie, anche quelle di un storage ostile.

### 4.3 Sblocco locale
| Metodo | Protegge da | Non protegge da |
|---|---|---|
| Passphrase | disco rubato, altri programmi finché bloccato | malware durante lo sblocco |
| TPM con PIN | disco rubato, spostamento del disco | malware dopo lo sblocco |
| TPM senza PIN | disco spostato su un altro PC | chi entra nella sessione o ottiene root sul PC |
| Portachiavi | disco rubato, quanto la password di login | qualsiasi programma dell'utente a portachiavi aperto |

Si parte con la sola passphrase. Portachiavi e TPM sono facoltativi e **non prioritari**. La chiave account **non** viene mai salvata in TPM o portachiavi; resta in RAM e si cancella dopo un timeout e al blocco dello schermo.

### 4.4 Aggiungere un PC
Con una sola passphrase non serve un'approvazione a distanza:

1. Da un PC già configurato si esporta un **file di connessione**: indirizzi e credenziali S3 cifrati verso l'account, più il segreto account cifrato.
2. Sul nuovo PC si importa il file e si digita la passphrase.
3. Per registrare, il nuovo PC crea le proprie chiavi, le certifica con l'account appena sbloccato e carica il certificato. Poi l'account si blocca di nuovo.

La passphrase verifica anche le chiavi pubbliche dell'account: un file di connessione o un bucket manomessi vengono rifiutati. La revoca è un documento firmato che indica l'ultimo manifest valido del PC; le credenziali S3 vanno revocate a parte.

La chiave per PC resta, anche se oggi la passphrase apre sempre l'account: costa poco e servirà allo sblocco del singolo PC (4.3).

## 5. Formato

### 5.1 Record
Unità minima: un fotogramma, un pezzo di audio, un testo. Ogni record è **un file age** cifrato verso la chiave mensile, quindi nessuna crittografia inventata da noi. Il contenuto include PC, sequenza, tipo, orario e schermo: il lettore li confronta con il manifest, così un record spostato altrove viene rifiutato.

Il costo fisso di age (qualche centinaio di byte) è trascurabile per immagini e audio; i testi vengono raggruppati.

### 5.2 Pacchetti
Un pacchetto raccoglie i record di una fascia di tempo fissa (5 minuti, configurabile), uno per livello. Serve solo a raggruppare i file: senza, ci sarebbero migliaia di file al giorno per schermo, e lo storage vedrebbe l'istante di ogni cattura. I record vengono comunque cifrati e scritti su disco appena prodotti:

| Livello | Contenuto | Retention predefinita |
|---|---|---|
| `full` | immagini originali, ogni 5s | 5 giorni |
| `thin` | immagini ridotte, 1 al minuto | 90 giorni |
| `audio` | Opus, tracce separate | 30 giorni |
| `text` | OCR, trascrizioni | 90 giorni |

Tutti i valori sono configurabili, ma niente dura più del testo, che è l'indice di tutto. La retention vale **ovunque**: S3, cartella locale, indici e miniature in cache. `thin` serve a conservare una traccia visiva dopo la scadenza di `full`, per la stessa durata del testo.

Deduplicazione di `full`: un fotogramma identico si salva di nuovo solo ogni 5 minuti; un cambiamento fino allo 0,5% dei blocchi (cursore, orologio) al massimo ogni 30 secondi, confrontando sempre con l'ultimo salvato. `thin`: lato lungo fino a 1280 pixel, qualità 60, solo se è cambiato qualcosa o ogni 10 minuti.

I livelli nascono **alla registrazione**: dopo, per creare le versioni ridotte servirebbe la chiave di lettura. La retention diventa così una semplice cancellazione di file, possibile senza chiavi.

- I pacchetti `text` si chiudono 60 secondi dopo la fascia: il testo arriva in ritardo.
- Il testo di uno schermo e quello di una traccia hanno tipi diversi: `application/x-wayrecall-text` e `application/x-wayrecall-speech` (orario d'inizio, durata, testo). Nello stesso livello `application/x-wayrecall-event`: avvio, stop, pausa, ripresa, disposizione degli schermi.
- I record si scrivono uno alla volta: un arresto improvviso perde solo quello in corso.
- L'elenco interno (orari, posizioni, hash di ogni record) è cifrato e permette di scaricare e verificare un solo record. Manca nei pacchetti recuperati dopo un arresto, che si leggono interi. Gli identificativi dei pacchetti sono casuali.
- A fine fascia il pacchetto si chiude e diventa immutabile.

### 5.3 Manifest
In chiaro, perché retention e trasferimento non devono richiedere chiavi, e firmato dal PC:

`versione, account, PC, sequenza, hash precedente, mese, livello, giorno, id pacchetto, lunghezza, hash, posizione e hash dell'elenco interno`

Ogni PC ha una catena. Il manifest resta anche dopo la cancellazione del pacchetto: l'app distingue "scaduto secondo la regola" da "mancante". Un lettore sbloccato potrà pubblicare un **checkpoint** firmato con l'ultimo stato visto di ogni PC, per dare un riferimento ai lettori nuovi e non verificare sempre tutta la catena.

In locale è un file che cresce. Su S3 sono oggetti `manifests/<PC>/<prima>-<ultima>.jsonl` (numeri di sequenza a 20 cifre), uno per invio, accorpati in uno ogni 288 invii (circa un giorno). Il lettore sceglie gli oggetti che coprono la catena senza buchi; sovrapposizioni ammesse, un buco nel mezzo è un errore.

### 5.4 Cartella locale
```
$XDG_DATA_HOME/wayrecall/
  account/     segreto cifrato, chiavi pubbliche, certificati, regola di retention
  device/      firma PC, lettura PC cifrata, chiavi mensili cifrate
  packs/       pacchetti chiusi
  open/        pacchetto in corso
  manifests/   catena del PC
  index/       indici locali, ricostruibili
```

### 5.5 Indice
Derivato e ricostruibile, mai sincronizzato. Il daemon non può aggiornarlo, perché non ha chiavi di lettura: lo fa l'app allo sblocco, leggendo i pacchetti `text`.

Un indice SQLCipher con FTS5, con chiave derivata dall'account. Quello del singolo PC, previsto, **non è fatto**: servirà con lo sblocco del singolo PC (4.3).

A ogni apertura, prima di mostrare risultati, l'app elimina dagli indici il testo scaduto. Se non viene aperta, l'indice resta su disco, cifrato, oltre la scadenza.

## 6. Registrazione

```
cattura → deduplicazione → OCR / trascrizione → cifratura → pacchetto → caricamento
          └────────────── solo RAM ───────────┘
```

- Testo in chiaro solo in RAM: core dump disattivati, temporanei mai su disco. Lo swap non cifrato resta un rischio da segnalare all'avvio.
- L'audio viene cifrato subito, in pezzi Ogg Opus fino a 30 secondi. Se la trascrizione resta indietro, i pezzi in attesa stanno in RAM, compressi, fino a 2 ore; oltre si saltano i più vecchi (restano salvati, senza testo). L'app potrà completare le trascrizioni mancanti dopo lo sblocco.
- **Dimentica gli ultimi minuti**: il daemon può cancellare senza chiavi i pacchetti non ancora caricati. Fatto per fasce intere, fino a 24 ore: manifest e pacchetti dicono solo il giorno, quindi i minuti di ogni pacchetto recente sono annotati solo sul PC (`recent.json`). Il ritardo di caricamento è configurabile, predefinito 0: si carica appena la fascia si chiude. Dopo il caricamento serve una cancellazione su S3, se le credenziali la permettono, e uno storage ostile potrebbe ignorarla.
- Pausa manuale, esclusione di app e indicatore.

## 7. Programmi

| Componente | Contenuto | Piattaforma |
|---|---|---|
| `core` | formato, chiavi, firme, verifica; niente rete né cattura | tutte |
| `daemon` | cattura, elaborazione, pacchetti, caricamento | Linux Wayland |
| `app` | sblocco, ricerca, visualizzazione, più storage insieme | Linux; altre in seguito |
| `storage` | stessa interfaccia per cartella e S3; nessuna chiave | tutte |

- `app` usa un toolkit nativo, **senza webview**: il testo registrato non è fidato e potrebbe contenere HTML ostile.
- Le immagini si decodificano con librerie in Rust sicuro; i file da altri PC sono comunque verificati (firma) prima della decodifica.

## 8. Storage

### 8.1 Configurazione
- **Uno di scrittura** per PC: cartella o S3.
- **Uno o più di lettura**: S3 o cartella. La cartella serve all'uso solo locale. Il lettore unisce i risultati di tutti.
- Un solo account per tutti i PC.

Struttura nel bucket (la cartella locale ha anche i file privati del PC, 5.4):
```
account/        segreto cifrato, certificati, revoche
epochs/<PC>/    chiavi mensili cifrate, caricate prima dei dati
manifests/<PC>/ oggetti numerati
packs/<PC>/<livello>/<giorno>/<pacchetto>
retention/<PC>  regola di retention firmata dal PC (8.3)
```

Ordine di invio: account e certificato, regola, chiavi mensili, pacchetti, poi il pezzo di manifest che li elenca. Un pacchetto si elimina dal PC subito dopo la conferma; lo stato dell'invio sta in `upload.json`, e se si perde si rimanda qualcosa due volte, senza perdere nulla. Prima di inviare un pacchetto se ne controlla l'hash contro il manifest: uno danneggiato resta sul PC.

### 8.2 Permessi S3
Ideale: chi registra può **solo aggiungere**, senza leggere, cancellare né sovrascrivere; credenziali di lettura separate, solo per chi consulta. Quanto è possibile dipende dal prodotto, e la scelta è dell'utente.

Garage (documentazione e segnalazioni lette il 1 dicembre 2026):

| | Garage |
|---|---|
| Permessi | per chiave e per **bucket** (lettura, scrittura, proprietario), non per prefisso |
| Solo aggiunta | **no**: secondo gli sviluppatori oggi non c'è modo di ottenerla (issue 1313) |
| Versioning, object lock | no; versioning previsto dal 2027 |
| Scadenza automatica (lifecycle) | sì, per l'azione di scadenza |

Conseguenze con Garage:
- **Un bucket per PC**: un PC compromesso può distruggere solo il proprio storico, non quello degli altri.
- Il bucket del PC è cancellabile da chi ruba le sue credenziali: serve un **backup del bucket fatto altrove**, con credenziali che il PC non ha.
- Credenziali di scrittura senza lettura: riducono ciò che un ladro può scaricare, che resta comunque cifrato.

Un comando di controllo proverà cosa permettono davvero le credenziali (leggere, cancellare, sovrascrivere) e lo dirà.

### 8.3 Retention
Impostazione locale del PC (comando `retention`), non firmata: uno storage ostile può ignorare qualunque regola. Su S3 si applica in due modi, anche insieme:
- il PC cancella i propri blocchi scaduti, se le credenziali lo permettono;
- una regola di scadenza del bucket per livello, che vale anche a PC spento.

Il lettore deve distinguere "scaduto" da "mancante": il PC pubblica la propria regola insieme ai manifest, firmata, solo a questo scopo.

### 8.4 Backup
Con S3 la cartella locale è solo un buffer (8.5), quindi il bucket è l'**unica copia** e il backup è necessario. È una copia degli oggetti cifrati, senza chiavi. Un backup conserva anche ciò che la retention ha cancellato.

### 8.5 Buffer locale
Con S3, un pacchetto viene eliminato dal PC appena il caricamento è confermato.

- Si invia il checksum e lo storage lo verifica; se il prodotto non lo fa, si usa la risposta disponibile, e il comando di controllo lo segnala. Provato su Garage 2.6: con un `x-amz-checksum-sha256` sbagliato risponde 400 e non salva nulla. Il corpo è anche firmato (SigV4 con hash del contenuto).
- **Limite accettato**: la conferma non prova che lo storage conservi davvero i dati.
- Restano sempre sul PC, perché piccoli e critici: chiavi mensili cifrate e manifest.
- Senza rete il buffer cresce fino a un limite configurabile (20 GiB). Raggiunto il limite la registrazione va in pausa e lo segnala, senza buttare dati non inviati. La retention vale comunque.
- La lettura, anche della cronologia di questo PC, richiede quindi S3 e le sue credenziali di lettura. Le immagini scaricate stanno solo in RAM; offline resta cercabile il testo già indicizzato.
- Passando da uso locale a S3, l'archivio esistente viene caricato e poi eliminato allo stesso modo.
- Le credenziali di scrittura stanno in un file 0600 (`storage.json`), perché il caricamento non chiede sblocco. Quelle di lettura sono cifrate verso l'account, legate a endpoint e bucket: spostate altrove non si aprono.
- Il servizio ottiene la rete (AF_INET, AF_INET6) solo se c'è un bucket. Non si può limitarla all'indirizzo dello storage: systemd ignora `IPAddressAllow` e `IPAddressDeny` nei servizi utente (provato con systemd 262).

### 8.6 Volumi
Misure sul portatile GNOME (un solo schermo 1080p, uso normale, pochi minuti):

| | per 10 minuti | per 8 ore | a regime |
|---|---|---|---|
| `full` senza deduplicazione | 38,5 MiB | 1,8 GiB | 9 GiB (5 giorni) |
| `full` con deduplicazione | 11 MiB | 0,5 GiB | 2,6 GiB (5 giorni) |
| `thin` | 1,1 MiB | 53 MiB | 4,6 GiB (90 giorni) |

La misura con deduplicazione copre solo 8 minuti: indicativa. `thin` pesa circa 110 KiB a immagine, quasi il doppio della stima iniziale. Audio (stima): 170 MB per 8 ore con 2 tracce a 24 kbit/s, circa 5 GB a regime. Il testo non è ancora stimabile.

## 9. Librerie

Versioni lette da crates.io e dal changelog di age il 1 dicembre 2026:

| Uso | Libreria | Nota |
|---|---|---|
| Cifratura record | `age` 0.12.1 | dichiarata beta prima della 1.0; formato age stabile. Con essa `core` arriva a circa 200 dipendenze, incluse traduzioni e algoritmi non usati: da valutare |
| Passphrase | `argon2` 0.6.0 | |
| Firme | `ed25519-dalek` 3.0.0 | |
| Derivazione, hash | `hkdf` 0.13.0, `blake3` 1.8.9 | |
| Indice | `rusqlite` 0.43.0 | `bundled-sqlcipher`, richiede OpenSSL 3 di sistema |
| OCR | `ort` 2.0.0-rc.15, modelli PP-OCRv6 tiny | ONNX Runtime precompilato; isolato in `crates/ocr/src/engine.rs` |
| Voce | Parakeet TDT v3 int8 e Silero VAD v6.2 con `ort` | scelto con misure |
| Audio | `opus` 0.4.0, `ogg` 0.9.2 | libopus compilata e incorporata |
| Scaricare il modello | `ureq` 3.5 (rustls) | solo `speech download`; il servizio resta senza rete |
| S3 | SigV4 scritto qui (`crates/storage`), su `ureq`, `hmac`, `sha2` | nessuna crate nuova; `rust-s3` 0.39 ne portava 41, con `aws-lc-sys` in C. Provato con gli esempi della documentazione AWS e su Garage. Niente multipart: un PUT fino a 5 GiB basta |
| Portachiavi | `secret-service` 6.0.0 | |
| TPM (non prioritario) | `tss-esapi` 7.7.0, o credenziali systemd | l'accesso diretto richiede di solito il gruppo `tss`, che su questo PC l'utente non ha: da provare la via systemd |

Post-quantum: chi copia oggi i blocchi potrebbe decifrarli con un computer quantistico futuro. `age` 0.12 elenca solo destinatari `tagpq`, per la sola cifratura; non ho trovato l'equivalente completo in Rust. Il formato ha una versione e un tipo di chiave, così il passaggio può avvenire con una nuova chiave mensile.

## 10. Verifiche previste

- Vettori di prova fissi per ogni formato, e decifratura incrociata con lo strumento `age` ufficiale.
- Manomissione: ogni byte modificato, record scambiati, pacchetti troncati, manifest ripetuti o mancanti devono dare errore.
- Storage ostile simulato: nasconde, ripete, inventa, cancella. Prova su un Garage vero in container.
- Arresto improvviso in ogni punto della scrittura: si perde al massimo il record in corso.
- Prova che il daemon non può rileggere: nessuna chiave di lettura in chiaro su disco o nei suoi file.
- Ripristino da zero con la sola chiave di recupero.
- Prima di usarlo con dati veri su uno storage esterno: revisione esterna della parte crittografica.

## 11. Ordine di lavoro

1. `core`: chiavi, record, pacchetti, manifest, verifiche.
2. Archivio locale: `run` scrive cifrato; i JPEG in chiaro restano solo come opzione di debug.
3. Lettura da riga di comando: creazione account, sblocco, elenco, estrazione, ripristino.
4. Deduplicazione e livelli.
5. Daemon e servizio systemd. Uno stop dal pannello **non** deve far ripartire il servizio.
6. OCR, indice, ricerca.
7. App.
8. Storage S3, più PC, comando di controllo dei permessi.
9. Audio e trascrizione. Anticipata: fatta.
10. Sblocco con portachiavi e TPM, facoltativo.

Dopo il punto 3 wayrecall è usabile in locale con dati cifrati.

## 12. Decisioni

Prese dal proprietario:
- S3 al posto di un server proprio; Garage in casa; i permessi li decide l'utente. Una sola passphrase per tutti i PC. **Sostituiscono** il server e la regola di retention firmata decisi prima.
- Il segreto account cifrato va anche nello storage.
- Retention configurabile: immagini 5 giorni, audio 30, testo 90.
- Ritardo di caricamento configurabile.
- Immagini ridotte conservate 90 giorni.
- Con S3, copia locale solo come buffer: eliminata alla conferma.
- TPM non obbligatorio e non prioritario.
- Ritardo di caricamento predefinito 0; fasce da 5 minuti, configurabili; buffer senza rete fino a 20 GiB, poi pausa con avviso.
- X25519 con formato versionato; post-quantum in seguito.

Toolkit dell'app: egui. Ancora da decidere: licenza (prima di pubblicare il repo).
