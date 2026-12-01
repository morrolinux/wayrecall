# Archivio cifrato e server: progetto

Stato: **approvato** il 1 dicembre 2026.
Decisioni: sezione 12.

## 1. Requisiti

Stabiliti dal proprietario:

1. Uso solo locale completo, senza server.
2. Server facoltativo, cifratura end-to-end. Sul server va tutto: schermate, trascrizioni, audio.
3. Massima sicurezza anche contro il server: si legge da un'app installata. Nessuna pagina web fornita dal server; un PC senza app non può leggere.
4. Più PC registrano sullo stesso server; il proprietario cerca su tutti insieme.
5. Passphrase lunga generata, più chiave di recupero.
6. Retention automatica sul server, secondo una regola firmata dal proprietario.
7. Server in casa, trasferibile su VPS; blocchi su disco o su S3, anche in cloud.
8. Elaborazioni (OCR, trascrizione) solo locali.

Principio: **un solo formato**. Senza server la cartella locale è l'archivio; con il server è un buffer di invio. Il daemon non sa leggere ciò che scrive.

## 2. Scrivere e leggere

| Operazione | Chiavi necessarie | Sblocco |
|---|---|---|
| Registrare e cifrare | pubbliche del PC | **nessuno** |
| Caricare sul server | firma del PC | **nessuno** |
| Cercare e guardare la cronologia di questo PC | lettura del PC | passphrase (in seguito anche portachiavi o TPM) |
| Cercare su tutti i PC | account | passphrase o chiave di recupero |
| Aggiungere o revocare un PC, cancellare, cambiare la retention | firma dell'account | passphrase o chiave di recupero |

Lo sblocco del singolo PC serve quindi **solo a leggere**. Registrazione e caricamento partono all'avvio della sessione e non chiedono nulla.

## 3. Modello delle minacce

| Scenario | Esito |
|---|---|
| Server o S3 letti da altri | contenuti protetti; visibili i metadati (sotto) |
| Server compromesso che modifica o inventa dati | rilevato: le firme non tornano |
| Server che cancella o nasconde dati | **non impedito**; rilevato dalla catena dei manifest se il buco è nel mezzo, o se l'app ha già visto uno stato più recente. Un'app nuova può non accorgersene |
| Disco del PC rubato, spento | protetto dalla cifratura, se la chiave di lettura non è ricavabile dal disco (vedi 4.3) |
| Malware con l'utente del PC, durante l'uso | **non protetto**: vede già lo schermo. Non ottiene la cronologia degli altri PC finché l'account resta bloccato |
| Malware presente mentre l'account è sbloccato | **non protetto**: legge tutto |
| PC che registra compromesso | non cancella né rilegge lo storico sul server; può aggiungere dati falsi a proprio nome |
| Passphrase rubata insieme al blocco cifrato dell'account | legge tutto, anche in futuro, finché non si ruota l'account |
| Perdita di passphrase **e** chiave di recupero | i dati non sono recuperabili |
| App o aggiornamento malevolo | **non protetto**: servono rilasci firmati |

"Zero trust" vale quindi per **riservatezza e integrità**, non per **disponibilità** e **metadati**. Il server vede: numero di PC, orari e volumi di caricamento, indirizzi IP, tipo e giorno di ogni blocco. Un VPS o un S3 in cloud non può leggere, ma può perdere o cancellare tutto: serve un backup altrove (8.4).

## 4. Chiavi

```
passphrase ─Argon2id─┐
                     ├─▶ segreto account (32 byte casuali)
chiave di recupero ──┘        ├─HKDF─▶ lettura account  (cifratura)
                              └─HKDF─▶ firma account    (Ed25519)

lettura account ──cifra──▶ lettura PC ──cifra──▶ chiave mensile ──▶ record
firma account ──certifica──▶ firma PC ──firma──▶ manifest
```

### 4.1 Account
- Segreto di 32 byte, generato una volta. È conservato solo cifrato, in due copie: sotto la passphrase e sotto la chiave di recupero.
- Passphrase: 7 parole da una lista di 7776, circa 90 bit, sempre generata. Argon2id con parametri scritti nel file (valore iniziale da misurare, minimo 256 MiB).
- Chiave di recupero: 256 bit casuali, stampata una volta con un codice di controllo.
- Cambiare la passphrase riscrive solo il blocco cifrato. Chi ha già copiato quello vecchio può ancora aprirlo con la vecchia passphrase: se è compromessa va **ruotato l'account**, che protegge i dati nuovi e non quelli già copiati.

### 4.2 PC
- **Firma PC** (Ed25519): firma manifest e richieste al server. Deve funzionare senza sblocco, quindi sta in un file 0600 (o nel TPM). Chi la ruba può scrivere dati falsi, non leggere.
- **Lettura PC**: la parte privata viene cifrata verso l'account e conservata così; in seguito, facoltativamente, anche nel portachiavi o nel TPM. Il daemon usa solo la parte pubblica.
- **Chiave mensile**: il daemon la genera, cifra la parte privata verso la lettura PC, salva e rilegge il file **prima** di usarla, poi scarta la privata. Se quel file si perde, il mese è illeggibile: per questo va sempre caricato prima dei dati e tenuto in doppia copia.

La chiave mensile permette di condividere o dismettere un periodo. Distruggerla equivale a una cancellazione solo se spariscono tutte le copie, anche quelle di un server ostile.

### 4.3 Sblocco locale
| Metodo | Protegge da | Non protegge da |
|---|---|---|
| Passphrase | disco rubato, altri programmi finché bloccato | malware durante lo sblocco |
| TPM con PIN | disco rubato, spostamento del disco | malware dopo lo sblocco |
| TPM senza PIN | disco spostato su un altro PC | chi entra nella sessione o ottiene root sul PC |
| Portachiavi | disco rubato, quanto la password di login | qualsiasi programma dell'utente a portachiavi aperto |

Si parte con la sola passphrase. Portachiavi e TPM sono facoltativi e **non prioritari**. La chiave account **non** viene mai salvata in TPM o portachiavi; resta in RAM e si cancella dopo un timeout e al blocco dello schermo.

### 4.4 Aggiungere un PC
1. Il nuovo PC genera le proprie chiavi e mostra un codice (impronta delle chiavi).
2. Un'app sbloccata mostra la richiesta; il proprietario confronta il codice.
3. L'app firma il certificato e comunica la chiave pubblica dell'account, verificata con lo stesso codice nei due sensi.

Nulla è accettato solo perché lo dice il server. La revoca è un documento firmato che indica l'ultimo manifest valido del PC.

## 5. Formato

### 5.1 Record
Unità minima: un fotogramma, un pezzo di audio, un testo. Ogni record è **un file age** cifrato verso la chiave mensile, quindi nessuna crittografia inventata da noi. Il contenuto include PC, sequenza, tipo, orario e schermo: il lettore li confronta con il manifest, così un record spostato altrove viene rifiutato.

Il costo fisso di age (qualche centinaio di byte) è trascurabile per immagini e audio; i testi vengono raggruppati.

### 5.2 Pacchetti
Un pacchetto raccoglie i record di una fascia di tempo fissa (10 minuti), uno per livello. Serve solo a raggruppare i file: senza, ci sarebbero migliaia di file al giorno per schermo, e il server vedrebbe l'istante di ogni cattura. I record vengono comunque cifrati e scritti su disco appena prodotti:

| Livello | Contenuto | Retention predefinita |
|---|---|---|
| `full` | immagini originali, ogni 5s | 5 giorni |
| `thin` | immagini ridotte, 1 al minuto | 90 giorni |
| `audio` | Opus, tracce separate | 30 giorni |
| `text` | OCR, trascrizioni | 90 giorni |

Tutti i valori sono configurabili. La retention vale **ovunque**: server, cartella locale, indici e miniature in cache. `thin` serve a conservare una traccia visiva dopo la scadenza di `full`, per la stessa durata del testo.

Deduplicazione di `full`: un fotogramma identico si salva di nuovo solo ogni 5 minuti o a nuova fascia; un cambiamento fino allo 0,5% dei blocchi (cursore, orologio) al massimo ogni 30 secondi, confrontando sempre con l'ultimo salvato. `thin`: lato lungo fino a 1280 pixel, qualità 60, solo se è cambiato qualcosa o ogni 10 minuti.

I livelli nascono **alla registrazione**: dopo, per creare le versioni ridotte servirebbe la chiave di lettura. La retention diventa così una semplice cancellazione di file, possibile senza chiavi.

- I record si scrivono uno alla volta: un arresto improvviso perde solo quello in corso.
- L'elenco interno (orari, posizioni, hash di ogni record) è cifrato e permette di scaricare e verificare un solo record. Manca nei pacchetti recuperati dopo un arresto, che si leggono interi. Gli identificativi dei pacchetti sono casuali.
- A fine fascia il pacchetto si chiude e diventa immutabile.

### 5.3 Manifest
In chiaro, perché il server deve poterlo usare, e firmato dal PC:

`versione, account, PC, sequenza, hash precedente, mese, livello, giorno, id pacchetto, lunghezza, hash, posizione e hash dell'elenco interno`

Ogni PC ha una catena. Il manifest resta anche dopo la cancellazione del pacchetto: l'app distingue "scaduto secondo la regola" da "mancante". L'app sbloccata può pubblicare un **checkpoint** firmato con l'ultimo stato visto di ogni PC, per dare un riferimento alle app nuove.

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

Due indici SQLCipher con FTS5: uno per questo PC (chiave derivata dalla lettura PC) e uno per tutti (derivata dall'account). Chi sblocca solo il PC non apre il secondo.

A ogni apertura, prima di mostrare risultati, l'app elimina dagli indici il testo scaduto. Se non viene aperta, l'indice resta su disco, cifrato, oltre la scadenza.

## 6. Registrazione

```
cattura → deduplicazione → OCR / trascrizione → cifratura → pacchetto → caricamento
          └────────────── solo RAM ───────────┘
```

- Testo in chiaro solo in RAM: core dump disattivati, temporanei mai su disco. Lo swap non cifrato resta un rischio da segnalare all'avvio.
- L'audio viene cifrato subito. Se la trascrizione resta indietro, l'audio in attesa sta in RAM; oltre un limite va in un file cifrato con una chiave solo in RAM, perso al riavvio. L'app può completare le trascrizioni mancanti dopo lo sblocco.
- **Dimentica gli ultimi minuti**: il daemon può cancellare senza chiavi i pacchetti non ancora caricati. Il ritardo di caricamento è configurabile, predefinito 0: si carica appena la fascia si chiude. Dopo il caricamento serve una cancellazione firmata dall'account, e un server ostile potrebbe ignorarla.
- Pausa manuale, esclusione di app e indicatore.

## 7. Programmi

| Componente | Contenuto | Piattaforma |
|---|---|---|
| `core` | formato, chiavi, firme, verifica; niente rete né cattura | tutte |
| `daemon` | cattura, elaborazione, pacchetti, caricamento | Linux Wayland |
| `app` | sblocco, ricerca, visualizzazione, gestione PC | Linux; altre in seguito |
| `server` | ricezione, consegna, retention | Linux |

- `app` usa un toolkit nativo, **senza webview**: il testo registrato non è fidato e potrebbe contenere HTML ostile.
- `server` è separato dal daemon e non include cattura né codice di decifratura.
- Le immagini si decodificano con librerie in Rust sicuro; i file da altri PC sono comunque verificati (firma) prima della decodifica.

## 8. Server

### 8.1 Operazioni
| Chi | Può |
|---|---|
| PC certificato | aggiungere manifest, pacchetti e chiavi mensili cifrate; sapere cosa è già arrivato |
| PC sbloccato (chiave derivata dalla lettura PC) | scaricare solo i propri pacchetti |
| Account (firma) | leggere tutto, cancellare, pubblicare certificati, revoche e regole |
| Passphrase (senza app associata) | scaricare il segreto account cifrato, per configurare un'app nuova |

Le richieste sono firmate con un numero monouso. Per la passphrase si deriva un valore separato (Argon2id, poi HKDF con un'etichetta propria): il server ne tiene solo l'hash. Un PC non può cancellare né sostituire nulla, e ha una quota.

### 8.2 Retention
Senza server la regola è una semplice impostazione del daemon. Con il server, la regola (giorni per livello e per PC, numero progressivo) è firmata dall'account. Il server la applica con il proprio orologio. Un server ostile può ignorarla o applicarla male: l'app segnala ciò che manca in anticipo, ma non può impedirlo né dimostrare che qualcosa sia stato davvero cancellato.

### 8.3 Dove gira
- Blocchi su disco o S3. Solo il server ha le credenziali S3; PC e app parlano solo con il server.
- In casa: raggiungibile in LAN, o da fuori via VPN o reverse proxy. TLS sempre: non protegge i contenuti, che sono già cifrati, ma i metadati e le richieste.
- Spostarlo su un VPS: copiare dati e configurazione, cambiare l'indirizzo. Le chiavi non cambiano, perché il server non ne ha.

### 8.4 Backup
Con il server la cartella locale è solo un buffer (8.5), quindi il server è l'**unica copia** e il backup è necessario. Il backup è una copia dei file cifrati, senza chiavi. Se la copia deve resistere a un server compromesso, non deve essere cancellabile da lui (versioning o object lock, da conciliare con la retention). Un backup conserva anche ciò che la retention ha cancellato.

### 8.5 Buffer locale
Con il server, un pacchetto viene eliminato dal PC appena il server ne conferma la ricezione.

- La conferma arriva solo dopo la scrittura durevole (fsync, o S3 con checksum), e riporta l'hash ricalcolato dal server: il PC lo confronta prima di eliminare.
- **Limite accettato**: la conferma non prova che il server conservi davvero i dati. Un guasto subito dopo, o un server che mente, li perde.
- Restano sempre sul PC, perché piccoli e critici: chiavi mensili cifrate e manifest.
- Senza rete il buffer cresce fino a un limite configurabile (proposta: 20 GiB). Raggiunto il limite la registrazione va in pausa e lo segnala, senza buttare dati non inviati. La retention vale comunque.
- La lettura, anche della cronologia di questo PC, richiede quindi il server. L'app tiene le immagini scaricate solo in RAM; offline resta cercabile il testo già indicizzato.
- Passando da uso locale a server, l'archivio esistente viene caricato e poi eliminato allo stesso modo.

### 8.6 Volumi
Stime per 8 ore, senza deduplicazione:

| PC | Dati | Upload medio |
|---|---|---|
| portatile GNOME, 1 schermo (329 KiB a immagine, misurati) | 1,8 GiB | 0,55 Mbit/s |
| 4 schermi | 6 GiB | 1,8 Mbit/s |
| audio, 2 tracce a 24 kbit/s | 170 MB | trascurabile |

Spazio a regime **sul server**, per ogni PC, registrando 8 ore tutti i giorni: immagini 9 GiB (portatile) o 30 GiB (4 schermi); immagini ridotte circa 2,5 GiB per schermo (supponendo 60 KiB l'una); audio circa 5 GB. Sul PC, di norma, solo la fascia in corso e quella in invio. Il testo non è ancora stimabile. La deduplicazione resta utile, soprattutto per banda e CPU.

## 9. Librerie

Versioni lette da crates.io e dal changelog di age il 1 dicembre 2026:

| Uso | Libreria | Nota |
|---|---|---|
| Cifratura record | `age` 0.12.1 | dichiarata beta prima della 1.0; formato age stabile. Con essa `core` arriva a circa 200 dipendenze, incluse traduzioni e algoritmi non usati: da valutare |
| Passphrase | `argon2` 0.6.0 | |
| Firme | `ed25519-dalek` 3.0.0 | |
| Derivazione, hash | `hkdf` 0.13.0, `blake3` 1.8.9 | |
| Indice | `rusqlite` 0.43.0 | ha `bundled-sqlcipher` |
| Portachiavi | `secret-service` 6.0.0 | |
| TPM (non prioritario) | `tss-esapi` 7.7.0, o credenziali systemd | l'accesso diretto richiede di solito il gruppo `tss`, che su questo PC l'utente non ha: da provare la via systemd |

Post-quantum: chi copia oggi i blocchi potrebbe decifrarli con un computer quantistico futuro. `age` 0.12 elenca solo destinatari `tagpq`, per la sola cifratura; non ho trovato l'equivalente completo in Rust. Il formato ha una versione e un tipo di chiave, così il passaggio può avvenire con una nuova chiave mensile.

## 10. Verifiche previste

- Vettori di prova fissi per ogni formato, e decifratura incrociata con lo strumento `age` ufficiale.
- Manomissione: ogni byte modificato, record scambiati, pacchetti troncati, manifest ripetuti o mancanti devono dare errore.
- Server ostile simulato: nasconde, ripete, inventa, ripristina vecchie regole.
- Arresto improvviso in ogni punto della scrittura: si perde al massimo il record in corso.
- Prova che il daemon non può rileggere: nessuna chiave di lettura in chiaro su disco o nei suoi file.
- Ripristino da zero con la sola chiave di recupero.
- Prima di usarlo con dati veri su un server esterno: revisione esterna della parte crittografica.

## 11. Ordine di lavoro

1. `core`: chiavi, record, pacchetti, manifest, verifiche.
2. Archivio locale: `run` scrive cifrato; i JPEG in chiaro restano solo come opzione di debug.
3. Lettura da riga di comando: creazione account, sblocco, elenco, estrazione, ripristino.
4. Deduplicazione e livelli.
5. Daemon e servizio systemd. Uno stop dal pannello **non** deve far ripartire il servizio.
6. OCR, indice, ricerca.
7. App.
8. Server, più PC, retention, S3.
9. Audio e trascrizione. Il formato li prevede da subito; si può anticipare.
10. Sblocco con portachiavi e TPM, facoltativo.

Dopo il punto 3 wayrecall è usabile in locale con dati cifrati.

## 12. Decisioni

Prese dal proprietario:
- Il segreto account cifrato va anche sul server.
- Retention configurabile: immagini 5 giorni, audio 30, testo 90.
- Ritardo di caricamento configurabile.
- Immagini ridotte conservate 90 giorni.
- Con il server, copia locale solo come buffer: eliminata alla conferma.
- TPM non obbligatorio e non prioritario.
- Ritardo di caricamento predefinito 0; fasce da 10 minuti; buffer senza rete fino a 20 GiB, poi pausa con avviso.
- X25519 con formato versionato; post-quantum in seguito.

Ancora da decidere: toolkit dell'app (fase 7), licenza (prima di pubblicare il repo).
