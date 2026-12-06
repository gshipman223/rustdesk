// Modified by GIA Consulting: About line for builds with remote management (Rust feature
// `gia_mgmt`). Without the feature, or on Web, `gia-mgmt-about` yields nothing to show.
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:url_launcher/url_launcher_string.dart';

class GiaMgmtAbout extends StatelessWidget {
  const GiaMgmtAbout({Key? key}) : super(key: key);

  Future<Map<String, dynamic>?> _load() async {
    try {
      final s = await bind.mainGetCommon(key: 'gia-mgmt-about');
      if (s.isEmpty) return null;
      final v = jsonDecode(s);
      return v is Map<String, dynamic> ? v : null;
    } catch (_) {
      return null;
    }
  }

  @override
  Widget build(BuildContext context) {
    return FutureBuilder<Map<String, dynamic>?>(
        future: _load(),
        builder: (context, snapshot) {
          final data = snapshot.data;
          if (data == null) return const SizedBox.shrink();
          final line = data['line']?.toString() ?? '';
          final url = data['url']?.toString() ?? '';
          return Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Padding(
                  padding: const EdgeInsets.symmetric(vertical: 4.0),
                  child: SelectionArea(child: Text(line))),
              if (url.isNotEmpty)
                Padding(
                    padding: const EdgeInsets.symmetric(vertical: 4.0),
                    child: InkWell(
                        onTap: () => launchUrlString(url),
                        child: Text(url,
                            style: const TextStyle(
                                decoration: TextDecoration.underline)))),
            ],
          );
        });
  }
}
