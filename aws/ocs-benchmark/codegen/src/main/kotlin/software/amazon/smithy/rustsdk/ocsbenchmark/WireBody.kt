/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.ocsbenchmark

import software.amazon.smithy.model.Model
import software.amazon.smithy.model.shapes.BlobShape
import software.amazon.smithy.model.shapes.EnumShape
import software.amazon.smithy.model.shapes.MemberShape
import software.amazon.smithy.model.shapes.StringShape
import java.nio.charset.StandardCharsets
import java.util.Base64

/** Convert a response test body to service wire bytes. */
internal object WireBody {
    /**
     * Decode base64 blob payloads and keep string payloads as UTF-8.
     *
     * Otherwise, the media type selects the conversion. Decode CBOR from base64, remove JSON whitespace outside
     * strings, and keep other bodies as UTF-8. Select the media type from `bodyMediaType`, the `Content-Type`
     * header, or the protocol content type, in that order.
     */
    fun of(
        body: String?,
        bodyMediaType: String?,
        headers: Map<String, String>,
        payload: MemberShape?,
        model: Model,
        protocol: WireProtocol,
    ): ByteArray {
        if (body == null) {
            return protocol.emptyResponseBody()
        }
        if (payload != null) {
            when (model.expectShape(payload.target)) {
                is BlobShape -> return Base64.getMimeDecoder().decode(body)
                is StringShape, is EnumShape -> return body.toByteArray(StandardCharsets.UTF_8)
                else -> {}
            }
        }
        val contentType =
            bodyMediaType
                ?: headers.entries.firstOrNull { it.key.equals("Content-Type", ignoreCase = true) }?.value
                ?: protocol.contentType
        if (isCbor(contentType)) {
            return Base64.getMimeDecoder().decode(body)
        }
        val bytes = body.toByteArray(StandardCharsets.UTF_8)
        return if (isJson(contentType)) minifyJson(bytes) else bytes
    }

    // Do not minify newline-delimited JSON because whitespace separates its records.
    private fun isJson(contentType: String): Boolean {
        val subtype = subtype(contentType)
        return subtype == "json" || subtype.endsWith("+json") || subtype.startsWith("x-amz-json-")
    }

    private fun isCbor(contentType: String): Boolean {
        val subtype = subtype(contentType)
        return subtype == "cbor" || subtype.endsWith("+cbor") || subtype.startsWith("x-amz-cbor-")
    }

    private fun subtype(contentType: String): String {
        val type = contentType.substringBefore(';').trim().lowercase()
        val slash = type.indexOf('/')
        return if (slash < 0) "" else type.substring(slash + 1)
    }

    /** Remove whitespace outside strings. Preserve number text, string escapes, and member order. */
    private fun minifyJson(body: ByteArray): ByteArray {
        val out = ByteArray(body.size)
        var n = 0
        var inString = false
        var i = 0
        while (i < body.size) {
            val b = body[i]
            if (inString) {
                out[n++] = b
                if (b == '\\'.code.toByte() && i + 1 < body.size) {
                    out[n++] = body[++i]
                } else if (b == '"'.code.toByte()) {
                    inString = false
                }
            } else if (b == '"'.code.toByte()) {
                inString = true
                out[n++] = b
            } else if (b != ' '.code.toByte() && b != '\n'.code.toByte() && b != '\r'.code.toByte() && b != '\t'.code.toByte()) {
                out[n++] = b
            }
            i++
        }
        return out.copyOf(n)
    }
}
