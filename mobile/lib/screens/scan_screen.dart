import 'package:material_ui/material_ui.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

/// Pairing details encoded in the agent's QR code:
/// `remotework://pair?host=…&port=…&pin=…&id=…&key=…&tls=…&public=…`
/// (`key`, `tls` and `public` are missing with older agents).
class PairingCode {
  const PairingCode({required this.host, required this.port, required this.pin, this.key, this.tls, this.publicHost});
  final String host;
  final int port;
  final String pin;

  /// One-time secret, accepted over the internet too.
  final String? key;

  /// Fingerprint of the computer's certificate.
  final String? tls;
  final String? publicHost;

  static PairingCode? tryParse(String? raw) {
    if (raw == null) return null;
    final uri = Uri.tryParse(raw.trim());
    if (uri == null || uri.scheme != 'remotework' || uri.host != 'pair') return null;
    final q = uri.queryParameters;
    final host = q['host'], pin = q['pin'];
    final port = int.tryParse(q['port'] ?? '');
    if (host == null || pin == null || port == null) return null;
    return PairingCode(host: host, port: port, pin: pin, key: q['key'], tls: q['tls'], publicHost: q['public']);
  }
}

/// Returned by [ScanScreen] when the user prefers typing the PIN.
const enterPinInstead = 'enter_pin';

/// Pops with a [PairingCode], [enterPinInstead], or null (back).
class ScanScreen extends StatefulWidget {
  const ScanScreen({super.key, this.computerName});

  /// Shown in the hint when pairing with a specific nearby computer.
  final String? computerName;

  @override
  State<ScanScreen> createState() => _ScanScreenState();
}

class _ScanScreenState extends State<ScanScreen> {
  bool _done = false;

  void _onDetect(BarcodeCapture capture) {
    if (_done) return;
    for (final b in capture.barcodes) {
      final code = PairingCode.tryParse(b.rawValue);
      if (code != null) {
        _done = true;
        Navigator.of(context).pop(code);
        return;
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      backgroundColor: Colors.black,
      appBar: AppBar(
        title: const Text('Scan QR code'),
        backgroundColor: Colors.transparent,
        foregroundColor: Colors.white,
      ),
      extendBodyBehindAppBar: true,
      body: Stack(children: [
        Positioned.fill(child: MobileScanner(onDetect: _onDetect)),
        Center(
          child: Container(
            width: 250,
            height: 250,
            decoration: BoxDecoration(
              border: Border.all(color: Colors.white, width: 3),
              borderRadius: BorderRadius.circular(24),
            ),
          ),
        ),
        Positioned(
          left: 24,
          right: 24,
          bottom: 40,
          child: SafeArea(
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              Text(
                'Point the camera at the QR code in the Remote Work window on '
                '${widget.computerName ?? 'your computer'}.',
                textAlign: TextAlign.center,
                style: const TextStyle(color: Colors.white, fontSize: 15),
              ),
              const SizedBox(height: 18),
              OutlinedButton.icon(
                onPressed: () {
                  _done = true;
                  Navigator.of(context).pop(enterPinInstead);
                },
                icon: const Icon(Icons.dialpad),
                label: const Text('Enter PIN instead'),
                style: OutlinedButton.styleFrom(
                  foregroundColor: Colors.white,
                  side: const BorderSide(color: Colors.white54),
                ),
              ),
            ]),
          ),
        ),
      ]),
    );
  }
}
