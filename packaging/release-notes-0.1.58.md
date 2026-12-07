## 0.1.58

**An outdated leak scan no longer blocks the queue.** Only one scan kernel runs at a time. A scan started under an older split or older scan rules used to keep that slot until it finished, which could take up to 6 hours, and then its results were thrown away and the inputs scanned again. Meanwhile, every run using those inputs stayed provisional. Now its inputs go back in the queue at once, the scan under the current rules starts on the next tick, and the old kernel's result is ignored when it lands. This works the same on every holdout-judged competition.
