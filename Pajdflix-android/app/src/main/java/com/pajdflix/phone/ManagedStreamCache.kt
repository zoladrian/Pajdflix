package com.pajdflix.phone

import java.io.File
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.SimpleFileVisitor
import java.nio.file.FileVisitResult
import java.nio.file.attribute.BasicFileAttributes
import java.io.IOException

/** Only the app's dedicated stream directory. walkFileTree never follows symbolic links. */
internal object ManagedStreamCache {
    fun clear(appCache: File) {
        val parent = appCache.canonicalFile.toPath()
        val root = parent.resolve("stream")
        check(root.parent == parent && root.fileName.toString() == "stream")
        if (!Files.exists(root, java.nio.file.LinkOption.NOFOLLOW_LINKS)) return
        Files.walkFileTree(root, object : SimpleFileVisitor<Path>() {
            override fun visitFile(file: Path, attrs: BasicFileAttributes): FileVisitResult {
                check(file.normalize().startsWith(root))
                Files.delete(file)
                return FileVisitResult.CONTINUE
            }

            override fun postVisitDirectory(dir: Path, failure: IOException?): FileVisitResult {
                if (failure != null) throw failure
                check(dir.normalize().startsWith(root))
                Files.delete(dir)
                return FileVisitResult.CONTINUE
            }
        })
    }
}
