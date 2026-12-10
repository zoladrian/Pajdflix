package com.pajdflix.phone

import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.extractor.Extractor
import androidx.media3.extractor.ExtractorInput
import androidx.media3.extractor.ExtractorOutput
import androidx.media3.extractor.IndexSeekMap
import androidx.media3.extractor.PositionHolder
import androidx.media3.extractor.TrackOutput
import androidx.media3.extractor.text.CueEncoder
import androidx.media3.extractor.text.CuesWithTiming
import androidx.media3.extractor.text.DefaultSubtitleParserFactory
import androidx.media3.extractor.text.SubtitleParser
import java.io.ByteArrayOutputStream

/** Map the text Media3 actually renders, including its handling of inline SRT markup. */
@androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)
internal fun cueTextReplacements(raw: String, fixed: String, mimeType: String): Map<String, String> {
    val format = Format.Builder().setSampleMimeType(mimeType).build()
    fun parse(text: String): List<CuesWithTiming> {
        val parser = DefaultSubtitleParserFactory().create(format)
        val bytes = text.toByteArray(Charsets.UTF_8)
        return buildList {
            parser.parse(bytes, 0, bytes.size, SubtitleParser.OutputOptions.allCues()) { add(it) }
        }
    }
    val originals = parse(raw)
    val repaired = parse(fixed)
    if (originals.size != repaired.size) return emptyMap()
    val changes = mutableMapOf<String, String>()
    val conflicts = mutableSetOf<String>()
    originals.zip(repaired).forEach { (original, replacement) ->
        if (original.startTimeUs != replacement.startTimeUs || original.durationUs != replacement.durationUs ||
            original.cues.size != replacement.cues.size) return emptyMap()
        original.cues.zip(replacement.cues).forEach cue@{ (from, to) ->
            val before = from.text?.toString() ?: return@cue
            val after = to.text?.toString() ?: return@cue
            if (before != after && before.length == after.length &&
                before.indices.all { before[it] == after[it] || before[it] == '\uFFFD' }) {
                val previous = changes.putIfAbsent(before, after)
                if (previous != null && previous != after) conflicts.add(before)
            }
        }
    }
    return changes.filterKeys { it !in conflicts }
}

/** Standalone caption timeline with overlapping cues preserved on every seek.
 * Media3 1.5.1's SubtitleExtractor drops an already active cue (androidx/media#2309).
 * Keep the original timeline and clip only the emitted sample, so backward seeks
 * work too, without changing the pinned player or its audio/video extractors.
 */
@androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)
internal class PolishSubtitleExtractor(private val sourceFormat: Format) : Extractor {
    private val parser = DefaultSubtitleParserFactory().create(sourceFormat)
    private val buffer = ByteArrayOutputStream()
    private val chunk = ByteArray(8_192)
    private val timeline = mutableListOf<CuesWithTiming>()
    private lateinit var output: TrackOutput
    private var loaded = false
    private var emitted = false
    private var seekUs = 0L

    override fun sniff(input: ExtractorInput): Boolean = true

    override fun init(output: ExtractorOutput) {
        this.output = output.track(0, C.TRACK_TYPE_TEXT)
        this.output.format(sourceFormat.buildUpon().setSampleMimeType(MimeTypes.APPLICATION_MEDIA3_CUES)
            .setCodecs(sourceFormat.sampleMimeType).setCueReplacementBehavior(parser.cueReplacementBehavior).build())
        output.endTracks()
        output.seekMap(IndexSeekMap(longArrayOf(0L), longArrayOf(0L), C.TIME_UNSET))
    }

    override fun seek(position: Long, timeUs: Long) {
        seekUs = timeUs.coerceAtLeast(0L)
        if (!loaded) buffer.reset()
        emitted = false
    }

    override fun read(input: ExtractorInput, seekPosition: PositionHolder): Int {
        if (!loaded) {
            val count = input.read(chunk, 0, chunk.size)
            if (count != C.RESULT_END_OF_INPUT) {
                check(buffer.size() + count <= 8 * 1024 * 1024) { "Plik napisów jest za duży" }
                buffer.write(chunk, 0, count)
                return Extractor.RESULT_CONTINUE
            }
            val bytes = buffer.toByteArray()
            parser.parse(bytes, 0, bytes.size, SubtitleParser.OutputOptions.allCues()) { timeline.add(it) }
            timeline.sortBy { it.startTimeUs }
            buffer.reset()
            loaded = true
        }
        if (!emitted) {
            val encoder = CueEncoder()
            timeline.forEach { cue ->
                val end = if (cue.durationUs == C.TIME_UNSET) Long.MAX_VALUE else cue.startTimeUs + cue.durationUs
                if (end > seekUs) {
                    val start = maxOf(cue.startTimeUs, seekUs)
                    val duration = if (cue.durationUs == C.TIME_UNSET) C.TIME_UNSET else end - start
                    val bytes = encoder.encode(cue.cues, duration)
                    output.sampleData(ParsableByteArray(bytes), bytes.size)
                    output.sampleMetadata(start, C.BUFFER_FLAG_KEY_FRAME, bytes.size, 0, null)
                }
            }
            emitted = true
        }
        return Extractor.RESULT_END_OF_INPUT
    }

    override fun release() {
        parser.reset()
        timeline.clear()
        buffer.reset()
    }
}
