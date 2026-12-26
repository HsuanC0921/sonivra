# Japanese speech fixture

This unmodified recording and its transcription come from Google FLEURS,
Japanese `ja_jp` test split, revision `70bb2e84b976b7e960aa89f1c648e09c59f894dd`.

Source: https://huggingface.co/datasets/google/fleurs

Archive: https://huggingface.co/datasets/google/fleurs/resolve/70bb2e84b976b7e960aa89f1c648e09c59f894dd/data/ja_jp/audio/test.tar.gz

License: Creative Commons Attribution 4.0 International.
https://creativecommons.org/licenses/by/4.0/

Attribution: Conneau et al., *FLEURS: Few-shot Learning Evaluation of Universal Representations of Speech*, 2022.
https://arxiv.org/abs/2205.12446

No speaker cloning or synthetic transcription results are used in these tests.
The application converts float WAV samples to normalized mono audio at runtime.

`decode/sample.mp3`, `decode/sample.m4a`, and `decode/sample.flac` are transcodes of the same FLEURS clip, used only to check that Windows can open common audio files.
