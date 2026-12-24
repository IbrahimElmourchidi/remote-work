import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter/foundation.dart';

import '../models/computer.dart';
import '../models/device.dart';

/// First half of the SHA-256 of a certificate, as the computer tells it.
String fingerprintOf(List<int> der) => sha256.convert(der).toString().substring(0, 32);

/// For connections on the local network. The computer signed its certificate
/// itself, so what counts is that it is the one known from pairing. [onSeen] gets
/// the fingerprint when none is known yet.
HttpClient localClient({String? tls, void Function(String fingerprint)? onSeen, Duration? timeout}) => HttpClient()
  ..connectionTimeout = timeout
  ..badCertificateCallback = (cert, _, _) {
    final seen = fingerprintOf(cert.der);
    onSeen?.call(seen);
    return tls == null || tls == seen;
  };

class FileException implements Exception {
  FileException(this.message, {this.lost = false});
  final String message;

  /// The computer could not be reached, or stopped answering: trying again may help.
  final bool lost;

  @override
  String toString() => message;
}

/// Stops a transfer.
class Cancel {
  bool cancelled = false;
  void call() => cancelled = true;
}

/// Files on the computer, reached the same way as the connection it belongs to.
class FileClient {
  FileClient(this.endpoint, {required this.encrypted, required this.tls, required this.token});

  final Endpoint endpoint;
  final bool encrypted;
  final String? tls;
  final String token;

  HttpClient _client() =>
      endpoint.secure ? (HttpClient()..connectionTimeout = const Duration(seconds: 10)) : localClient(tls: tls, timeout: const Duration(seconds: 5));

  @visibleForTesting
  Uri uri(String path, Map<String, String> query) => Uri(
        scheme: encrypted || endpoint.secure ? 'https' : 'http',
        host: endpoint.host,
        port: endpoint.port,
        path: path,
        queryParameters: query,
      );

  Future<T> _request<T>(
    String method,
    Uri uri,
    Future<T> Function(HttpClientResponse res) read, {
    Future<void> Function(HttpClientRequest req)? prepare,
  }) async {
    final client = _client();
    try {
      final req = await client.openUrl(method, uri);
      req.headers.set(HttpHeaders.authorizationHeader, 'Bearer $token');
      await prepare?.call(req);
      final res = await req.close();
      if (res.statusCode >= 300) {
        final said = (await utf8.decodeStream(res)).trim();
        throw FileException(said.isEmpty || said.length > 300 ? 'The computer answered ${res.statusCode}.' : said);
      }
      return await read(res);
    } on FileException {
      rethrow;
    } on IOException {
      throw FileException('The connection to the computer was lost.', lost: true);
    } finally {
      client.close(force: true);
    }
  }

  /// Null = the user's home folder.
  Future<RemoteFolder> list([String? path]) => _request(
        'GET',
        uri('/api/files', {'path': ?path}),
        (res) async => RemoteFolder.fromJson(jsonDecode(await utf8.decodeStream(res)) as Map<String, dynamic>),
      );

  /// Continues where an earlier attempt into [target] stopped. Returns false
  /// when it was cancelled.
  Future<bool> download(String path, File target, {void Function(int done, int total)? onProgress, Cancel? cancel}) {
    return _request('GET', uri('/api/file', {'path': path}), prepare: (req) async {
      final have = await target.exists() ? await target.length() : 0;
      if (have > 0) req.headers.set(HttpHeaders.rangeHeader, 'bytes=$have-');
    }, (res) async {
      final resumed = res.statusCode == HttpStatus.partialContent;
      final out = await target.open(mode: resumed ? FileMode.writeOnlyAppend : FileMode.writeOnly);
      try {
        var done = resumed ? await out.length() : 0;
        final total = res.contentLength < 0 ? -1 : done + res.contentLength;
        onProgress?.call(done, total);
        await for (final chunk in res) {
          if (cancel?.cancelled ?? false) return false;
          await out.writeFrom(chunk);
          done += chunk.length;
          onProgress?.call(done, total);
        }
        if (total >= 0 && done != total) throw FileException('The connection to the computer was lost.', lost: true);
        return true;
      } finally {
        await out.close();
      }
    });
  }

  /// Puts a file into [dir] (null = Downloads) and returns where it is there.
  /// Returns null when it was cancelled.
  Future<RemoteFile?> upload(File file, String name, {String? dir, void Function(int done, int total)? onProgress, Cancel? cancel}) async {
    final total = await file.length();
    var done = 0;
    try {
      return await _request('PUT', uri('/api/upload', {'name': name, 'dir': ?dir}), prepare: (req) async {
        req.contentLength = total;
        await req.addStream(file.openRead().map((chunk) {
          if (cancel?.cancelled ?? false) throw const _Cancelled();
          done += chunk.length;
          onProgress?.call(done, total);
          return chunk;
        }));
      }, (res) async => RemoteFile.fromJson(jsonDecode(await utf8.decodeStream(res)) as Map<String, dynamic>));
    } on _Cancelled {
      return null;
    }
  }
}

class _Cancelled implements Exception {
  const _Cancelled();
}
