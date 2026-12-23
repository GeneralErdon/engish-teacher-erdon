# Android milestone 2: what to try

A test build of the phone app that talks. The tutor's voice (Kokoro) and the speech recognition (Moonshine) run on the phone and come inside the app, so there is nothing to download. Your voice stays on the phone: only the text of the conversation goes to your AI provider.

Download `voice-tutor-android-m2-arm64.apk` below on the phone and open it. It installs over the last test build and keeps your settings and notes.

1. **Call:** in Practice, tap **Call**. The first time, Android asks for the microphone: allow it, and the call opens. The first answer takes longer, because the models are loading.
2. **Talk for a few turns.** Does it hear you well? Does the voice break up or make you wait?
3. **Interrupt the tutor** while it speaks. Try it with headphones and without them.
4. **Make a mistake on purpose**, such as "Yesterday I goed to the park". The recognizer sometimes tidies a mistake up, and then the tutor cannot correct it: tell me if that happens often.
5. **Leave the app during a call and come back.** The call ends, its note is written, and the microphone stays off until you tap something.
6. **The microphone button** in the chat: record one message and send it.
7. **Settings → Voice:** listen to other voices, and change the speed.
8. **Settings → Voice → Check the speed.** Tap **Copy the result** and send it to me. Reading the 5 sentences is optional, but it helps. If it asks you to end the conversation right after a call, wait 10 seconds and tap again: the call is still saving its note.
9. **OpenRouter, if you want:** in Settings → AI provider, add it as an OpenAI-compatible provider, with the address `https://openrouter.ai/api/v1`, your key and a model.

If something fails, send a screenshot and say what you were doing.
