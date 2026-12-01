`silero_vad.onnx`: Silero VAD v6.2, MIT, https://github.com/snakers4/silero-vad
(`src/silero_vad/data/silero_vad.onnx`), sha256
`1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3`.

The transcription model is not here: `wayrecall speech download` fetches it.
NVIDIA Parakeet TDT 0.6b v3, CC-BY-4.0, converted to ONNX and reduced to 8 bits
by istupakov (https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx).
Revision and hashes: `src/model.rs`.

`../tests/*.ogg`: from FLEURS (Google), Italian test set, CC-BY-4.0, re-encoded.
